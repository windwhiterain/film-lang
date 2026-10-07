//! Pitch-preserving speed change: length, pitch, and drift against the picture.
//!
//! Three separate claims, kept apart because they fail apart:
//!
//! * **Length.** The output is `round(len / rate)` samples, always. Trivial to
//!   state and the place a rate change goes wrong.
//! * **Pitch.** Unchanged, because WSOLA copies samples at their original
//!   spacing. Measured here by autocorrelation, because "we did not resample" is
//!   a claim about the implementation and the test is about the waveform.
//! * **Drift.** The gap between the audio the kernel produces and the audio the
//!   picture's own integer frame count implies. This is the number that decides
//!   whether a film is in sync, and it is the one the old renderer got wrong.

mod support;

use film_exec::audio::stretch::Stretch;
use film_exec::audio::{
    AudioFormat, Samples, frames_for_samples, millis, samples_for_frames, stretch,
};
use film_exec::plan::SpeedSpec;
use film_ir::{Fps, Frame};

use film_exec::ledger::LayerTiming;

const RATE: u32 = 48_000;
const FPS: Fps = Fps { num: 24, den: 1 };

fn format_of(channels: usize) -> AudioFormat {
    AudioFormat::new(RATE, channels)
}

/// A sine of `seconds` at `hz` and peak `amplitude`, mono.
fn sine(seconds: f64, hz: f64, amplitude: f64) -> Samples {
    let frames = (seconds * RATE as f64).round() as usize;
    let data: Vec<f64> = (0..frames)
        .map(|n| {
            let t = n as f64 / RATE as f64;
            amplitude * (std::f64::consts::TAU * hz * t).sin()
        })
        .collect();
    Samples::from_interleaved(data, format_of(1))
}

/// A signal whose every sample differs, so a length change cannot be hidden by
/// two identical samples being swapped.
fn ramp(frames: usize) -> Samples {
    Samples::from_interleaved(
        (0..frames).map(|n| (n as f64) * 1e-4).collect(),
        format_of(1),
    )
}

// ------------------------------------------------------------------ length

#[test]
fn unity_speed_is_bit_exact() {
    // Not "very close". Every bit. A clip with no speed change must come out of
    // the audio path identical to how it went in, or every unretimed clip picks
    // up an envelope it never asked for — a 2048-sample fade at each end and a
    // cross-fade every 1024 samples, which is the whole signal shaped by a
    // window that has no business being there at 1.0x.
    let input = sine(1.0, 440.0, 0.7);
    let output = stretch(&input, 1.0).expect("a rate of 1.0 is legal");

    assert_eq!(output, input, "1.0x must be the identity, bit for bit");
    assert_eq!(output.frames(), input.frames());
    for n in 0..input.frames() {
        assert_eq!(
            output.data()[n].to_bits(),
            input.data()[n].to_bits(),
            "sample {n} moved at unity speed"
        );
    }
}

#[test]
fn unity_speed_is_bit_exact_for_stereo_and_silence_too() {
    let stereo = Samples::from_interleaved(
        (0..8_000).map(|n| (n as f64 * 0.01).cos()).collect(),
        format_of(2),
    );
    assert_eq!(stretch(&stereo, 1.0).expect("legal"), stereo);

    let silent = Samples::silence(4_321, format_of(2));
    assert_eq!(stretch(&silent, 1.0).expect("legal"), silent);
}

#[test]
fn twice_as_fast_halves_the_length() {
    // Paper: 48000 samples at 2.0x is 24000.
    let input = ramp(48_000);
    let output = stretch(&input, 2.0).expect("2.0x is legal");
    assert_eq!(output.frames(), 24_000);
    assert_eq!(output.frames() as i64, (input.frames() as i64) / 2);
}

#[test]
fn half_speed_doubles_the_length() {
    // And the other direction, which is the one a slow-motion clip needs. 0.5 is
    // inside `atempo`'s legal window too, so a defect here would not have shown
    // up in the old renderer either.
    let input = ramp(24_000);
    let output = stretch(&input, 0.5).expect("0.5x is legal");
    assert_eq!(output.frames(), 48_000);
}

#[test]
fn the_output_is_always_round_length_over_rate() {
    // The stated contract, over rates on both sides of unity and far outside
    // `atempo`'s legal window.
    let input = ramp(48_000);
    for rate in [
        0.125, 0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 3.0, 4.0, 7.5, 8.0, 16.0,
    ] {
        let output = stretch(&input, rate).expect("a positive rate is legal");
        let want = (input.frames() as f64 / rate).round() as usize;
        assert_eq!(
            output.frames(),
            want,
            "at {rate}x expected {want} samples, got {}",
            output.frames()
        );
    }
}

#[test]
fn an_empty_or_silent_stream_stretches_to_nothing_without_a_panic() {
    let empty = Samples::silence(0, format_of(2));
    let out = stretch(&empty, 4.0).expect("an empty stream is not an error");
    assert_eq!(out.frames(), 0);
    assert_eq!(out.channels(), 2);

    let silent = Samples::silence(9_600, format_of(1));
    let out = stretch(&silent, 2.0).expect("silence is not an error");
    assert_eq!(out.frames(), 4_800);
    assert!(out.is_digital_silence(), "silence stays silence");
}

#[test]
fn a_non_positive_or_non_finite_rate_is_refused() {
    let input = ramp(1_000);
    for bad in [0.0, -1.0, -0.5, f64::NAN, f64::INFINITY] {
        let error = support::expect_error(stretch(&input, bad));
        assert!(
            matches!(error, film_exec::ExecError::SpeedNotPositive { .. }),
            "expected SpeedNotPositive for {bad}, got {error:?}"
        );
    }
}

// ------------------------------------------------------------------- pitch

/// The period of a periodic signal, in samples, by normalised autocorrelation.
///
/// Deliberately not an FFT: the point is to see where the waveform repeats, and
/// autocorrelation answers that directly. Normalised so a quiet passage cannot
/// out-score a loud one.
fn period(data: &[f64], min_lag: usize, max_lag: usize) -> f64 {
    let n = data.len();
    let mut best_lag = 0;
    let mut best = f64::NEG_INFINITY;
    for lag in min_lag..=max_lag {
        let mut dot = 0.0;
        let mut ea = 0.0;
        let mut eb = 0.0;
        for i in 0..(n - lag) {
            dot += data[i] * data[i + lag];
            ea += data[i] * data[i];
            eb += data[i + lag] * data[i + lag];
        }
        if ea <= 0.0 || eb <= 0.0 {
            continue;
        }
        let score = dot / (ea * eb).sqrt();
        if score > best {
            best = score;
            best_lag = lag;
        }
    }
    best_lag as f64
}

#[test]
fn pitch_is_preserved_where_a_resampler_would_have_shifted_it() {
    // The defining property. Playback-rate change — resampling — would put a
    // 440 Hz sine at 880 Hz at 2x and 1760 Hz at 4x. WSOLA never resamples, so
    // the period must not move.
    //
    // The correlation search is skipped over the first 4096 samples: that is
    // where the stream's head is windowed down, and a windowed head is not yet a
    // steady tone.
    let input = sine(1.0, 440.0, 0.7);
    let before = period(&input.data()[4096..], 60, 200);
    assert!(
        (before - RATE as f64 / 440.0).abs() < 2.0,
        "the fixture should be a 440 Hz tone, period {} samples",
        before
    );

    for rate in [0.5, 2.0, 4.0, 8.0] {
        let output = stretch(&input, rate).expect("a positive rate is legal");
        let skip = 4096.min(output.frames() / 4);
        let after = period(&output.data()[skip..], 60, 200);
        assert!(
            (after - before).abs() < 2.0,
            "at {rate}x the period moved from {before} to {after} samples: \
             {before:.2} -> {:.2} Hz. A rate change that resamples would have \
             moved it by the rate itself.",
            RATE as f64 / after
        );
    }
}

#[test]
fn a_slower_rate_does_not_raise_the_pitch_either() {
    // The direction people forget. 0.5x played by resampling is an octave *up*.
    let input = sine(1.0, 440.0, 0.7);
    let output = stretch(&input, 0.5).expect("legal");
    let after = period(&output.data()[4096..], 60, 200);
    let before = period(&input.data()[4096..], 60, 200);
    assert!((after - before).abs() < 2.0, "period {before} -> {after}");
}

#[test]
fn the_output_is_still_a_waveform_rather_than_silence_or_rubbish() {
    // A length and a period can both be right while the signal is destroyed, so
    // the amplitude and the spectral neighbourhood are checked too. The peak
    // must survive within the window's passband, and the correlation must be
    // close to 1 — a spliced-up waveform scores near 0.9 and a resampled one
    // scores near 1 at the *wrong* lag, which the period test above catches.
    let input = sine(1.0, 440.0, 0.7);
    let output = stretch(&input, 4.0).expect("legal");
    assert!(
        output.peak() > 0.5 && output.peak() <= 0.7 + 1e-9,
        "peak {} should be close to the input's 0.7",
        output.peak()
    );
    let data = &output.data()[4096..];
    let lag = period(data, 60, 200) as usize;
    let mut dot = 0.0;
    let mut ea = 0.0;
    let mut eb = 0.0;
    for i in 0..(data.len() - lag) {
        dot += data[i] * data[i + lag];
        ea += data[i] * data[i];
        eb += data[i + lag] * data[i + lag];
    }
    let correlation = dot / (ea * eb).sqrt();
    assert!(
        correlation > 0.95,
        "a 4x-stretched tone should still correlate with itself at {correlation}"
    );
}

// --------------------------------------------------------- against picture

#[test]
fn drift_against_the_picture_at_4x_is_measured() {
    // **The number.** The picture's length comes from the ledger's integer
    // arithmetic; the audio's length comes from the kernel. They are two
    // independent computations of how long one clip is, and the difference is
    // the drift.
    //
    // The old renderer measured about 11 ms of drift at 4.0x from chained
    // `atempo` stages. Here the output length is `round(len / rate)` *by
    // construction* — the window loop never feeds back into it — so the residual
    // is the rounding of `len / rate` to a whole sample and nothing else.
    let asset_fps = FPS;
    let src_frames = 24i64; // one second of 24 fps source
    let speed = SpeedSpec::constant(4.0).expect("4.0 is a legal speed");

    // The picture: exactly the arithmetic `Plan::compile` will run.
    let timing = LayerTiming::new(Frame(0), Frame(0), Frame(src_frames), asset_fps, FPS, speed)
        .expect("the ledger resolves this timing");
    let picture_frames = timing.len().0;
    assert_eq!(
        picture_frames, 6,
        "24 source frames at 4.0x is 6 timeline frames"
    );

    // The audio: one second of 48 kHz source, sped up four times.
    let source = ramp(RATE as usize);
    let sped = stretch(&source, 4.0).expect("4.0x is legal");
    let expected_samples = samples_for_frames(picture_frames, FPS, RATE);
    let drift = sped.frames() as i64 - expected_samples;

    println!(
        "drift at 4.0x: audio {} samples, picture wants {}, drift {} samples ({:.4} ms)",
        sped.frames(),
        expected_samples,
        drift,
        millis(drift, RATE)
    );
    assert_eq!(
        drift,
        0,
        "at 4.0x the audio is {drift} samples ({:.4} ms) away from the picture's length",
        millis(drift, RATE)
    );
    assert_eq!(sped.frames() as i64, expected_samples);
    // And the picture's own view of it, read back on the integer clock.
    assert_eq!(
        frames_for_samples(sped.frames() as i64, FPS, RATE),
        picture_frames
    );
}

#[test]
fn drift_is_zero_at_every_rate_that_divides_a_frame_evenly() {
    // The clean case. When `src_frames / rate` is a whole number of frames, the
    // audio length and the picture's frame count agree exactly, and the drift is
    // not "small" — it is zero.
    let src_frames = 48i64; // two seconds at 24 fps
    for rate in [0.5, 1.0, 2.0, 4.0, 8.0] {
        let speed = SpeedSpec::constant(rate).expect("a positive rate is legal");
        let timing = LayerTiming::new(Frame(0), Frame(0), Frame(src_frames), FPS, FPS, speed)
            .expect("the ledger resolves this timing");
        let picture_frames = timing.len().0;

        let source_samples = samples_for_frames(src_frames, FPS, RATE) as usize;
        let source = ramp(source_samples);
        let sped = stretch(&source, rate).expect("a positive rate is legal");

        let expected = samples_for_frames(picture_frames, FPS, RATE);
        let drift = sped.frames() as i64 - expected;
        println!(
            "rate {rate}: picture {picture_frames} frames, audio {} samples, drift {drift} \
             ({:.4} ms)",
            sped.frames(),
            millis(drift, RATE)
        );
        assert_eq!(
            drift, 0,
            "at {rate}x the audio is {drift} samples from the picture's {picture_frames} frames"
        );
        // 48 / rate is whole at these rates, so the ledger's `ceil` is exact.
        assert_eq!(picture_frames as f64, src_frames as f64 / rate);
    }
}

#[test]
fn at_a_rate_that_does_not_divide_evenly_the_picture_is_up_to_one_frame_longer() {
    // The honest, measured answer for the awkward rates — and it is *not* zero,
    // and claiming it was would be the kind of claim this project keeps having
    // to retract.
    //
    // The ledger **ceils** a clip's timeline length, because its job is to put
    // the last source frame on screen: 48 source frames at 1.25x is 38.4 frames
    // of programme, and the picture has to be 39 frames because frames are
    // indivisible. The audio is 38.4 frames long because a sample count is not.
    //
    // So the picture is up to one frame longer than its own audio, and the mix
    // fills the remainder with silence. That is the correct answer — the
    // alternative, an audio stream that overruns the picture, is the drift this
    // whole test is about. Asserted below: the gap is never negative, never more
    // than a frame, and the mix's length is the timeline's.
    let src_frames = 48i64;
    for rate in [1.25, 1.5, 3.0, 6.0] {
        let speed = SpeedSpec::constant(rate).expect("a positive rate is legal");
        let timing = LayerTiming::new(Frame(0), Frame(0), Frame(src_frames), FPS, FPS, speed)
            .expect("the ledger resolves this timing");
        let picture_frames = timing.len().0;

        let source_samples = samples_for_frames(src_frames, FPS, RATE) as usize;
        let source = ramp(source_samples);
        let sped = stretch(&source, rate).expect("a positive rate is legal");

        let timeline_samples = samples_for_frames(picture_frames, FPS, RATE);
        let gap = timeline_samples - sped.frames() as i64;
        let one_frame = samples_for_frames(1, FPS, RATE);
        println!(
            "rate {rate}: exact audio {:.3} frames, picture {picture_frames} frames, \
             gap {gap} samples ({:.3} ms, {:.2} frames)",
            src_frames as f64 / rate,
            millis(gap, RATE),
            gap as f64 / one_frame as f64
        );

        assert!(
            gap >= 0,
            "at {rate}x the audio ({}) must not overrun the picture ({timeline_samples})",
            sped.frames()
        );
        assert!(
            gap < one_frame,
            "at {rate}x the gap is {gap} samples, more than the {one_frame} of one frame"
        );

        // And the mix turns that gap into silence of exactly the timeline's
        // length, which is the property that keeps the picture in sync.
        let bed = film_exec::audio::Bed::new("sped", Frame(0), sped);
        let (mixed, _) = film_exec::audio::mix(
            &[bed],
            Frame(picture_frames),
            FPS,
            AudioFormat::new(RATE, 1),
        )
        .expect("the bed fits the timeline it was measured against");
        assert_eq!(mixed.frames() as i64, timeline_samples);
        assert_eq!(
            mixed.peak() > 0.0,
            true,
            "the first sample of the bed is still there"
        );
    }
}

#[test]
fn a_sped_up_bed_never_overruns_the_timeline_it_was_measured_against() {
    // The one-sided version of the above, over every rate, because an overrun is
    // an error rather than a rounding: `mix` refuses it.
    let src_frames = 48i64;
    for rate in [
        0.125, 0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0, 4.0, 7.5, 8.0, 16.0,
    ] {
        let speed = SpeedSpec::constant(rate).expect("a positive rate is legal");
        let timing = LayerTiming::new(Frame(0), Frame(0), Frame(src_frames), FPS, FPS, speed)
            .expect("the ledger resolves this timing");
        let source = ramp(samples_for_frames(src_frames, FPS, RATE) as usize);
        let sped = stretch(&source, rate).expect("a positive rate is legal");
        let bed = film_exec::audio::Bed::new("sped", Frame(0), sped);
        film_exec::audio::mix(&[bed], timing.len(), FPS, AudioFormat::new(RATE, 1))
            .unwrap_or_else(|e| panic!("at {rate}x the bed did not fit its own timeline: {e}"));
    }
}

#[test]
fn no_tempo_staging_is_needed_where_atempo_would_have_needed_two_stages() {
    // `atempo` is only defined over [0.5, 2.0] and *rejects* anything outside,
    // so 4.0x needed two stages chained together — and that chain is where the
    // old renderer's 11 ms came from. `numeric::atempo_stages` still encodes
    // that staging for the paths that speak ffmpeg; WSOLA simply has no such
    // limit, because the analysis hop is defined for any positive rate.
    let stages = film_render::numeric::atempo_stages(4.0);
    assert_eq!(
        stages,
        vec![2.0, 2.0],
        "ffmpeg's atempo still needs two stages at 4.0x, and the old renderer did"
    );

    // The same clip, one call, no staging, and the length still lands.
    let source = ramp(RATE as usize);
    let one_call = stretch(&source, 4.0).expect("4.0x needs no staging here");
    assert_eq!(one_call.frames(), 12_000);

    // And the rates that `atempo` cannot take at all.
    for rate in [0.25, 3.0, 6.0, 12.0] {
        let out = stretch(&source, rate).expect("WSOLA has no legal window");
        assert_eq!(
            out.frames() as i64,
            (source.frames() as f64 / rate).round() as i64,
            "at {rate}x"
        );
    }
}

#[test]
fn the_same_stretch_gives_the_same_bytes_twice() {
    // SPEC C3. The correlation search is a bounded scan with a documented
    // tie-break, so it cannot pick a different offset on a second run; this is
    // what makes that claim an observation rather than an intention.
    let input = sine(0.5, 440.0, 0.7);
    let first = stretch(&input, 3.0).expect("legal");
    let second = stretch(&input, 3.0).expect("legal");
    assert_eq!(first, second, "a rate change must be reproducible (C3)");
    assert_eq!(
        support::fnv1a(&first.to_f32le()),
        support::fnv1a(&second.to_f32le()),
        "and identical on the wire"
    );
}

#[test]
fn a_custom_window_still_hits_the_same_length() {
    // `frame` and `search` are the only tuning numbers, and neither may change
    // the length — the length is the picture's business, and the window is the
    // quality's.
    let input = sine(0.5, 440.0, 0.7);
    for (frame, search) in [(256usize, 32usize), (1024, 128), (4096, 512)] {
        let tuned = Stretch { frame, search };
        let out = tuned.apply(&input, 4.0).expect("legal");
        assert_eq!(
            out.frames(),
            (input.frames() as f64 / 4.0).round() as usize,
            "frame {frame} search {search} must not change the length"
        );
        assert_eq!(out.sample_rate(), RATE);
        assert_eq!(out.channels(), 1);
    }
}
