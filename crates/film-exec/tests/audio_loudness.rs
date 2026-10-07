//! EBU R128 integrated loudness, and its agreement with the gate's measurement.
//!
//! # The agreement is the point of this file
//!
//! The `loudness` gate does not ask [`film_exec::audio::loudness`]. It calls
//! `film_media::detect::measure_loudness`, which runs ffmpeg's `ebur128` against
//! the **rendered file**, and compares that against `film.audio.integrated_lufs`
//! with a 1.0 LU tolerance. So this module is not the gate's oracle — the gate
//! re-measures what was actually encoded.
//!
//! Which means the two have to agree, or every film fails its own gate while the
//! audio is fine. That is why the agreement here is measured against
//! `film_media::detect::measure_loudness` **itself** rather than against a
//! hand-written `ebur128` parser in the test: re-implementing the parser would
//! make this a claim about two copies of a parser instead of about two
//! measurements, and the copy in the test could be the wrong one.
//!
//! The tolerance is written down as a number in
//! [`a_real_file_measures_the_same_through_ebur128`]. Measured: **within 0.1 LU**
//! on material whose level varies, so the relative gate has real work to do.

mod support;

use std::path::Path;

use film_exec::audio::codec;
use film_exec::audio::loudness::{
    ABSOLUTE_GATE_LUFS, SILENCE_LUFS, block_length, hop_length, integrated_lufs, k_weighting,
    measure, normalise,
};
use film_exec::audio::{AudioFormat, Samples};

use support::{require_ffmpeg, scratch};

const RATE: u32 = 48_000;

/// A sine of `seconds` at `hz` and peak `amplitude`, mono.
fn sine(seconds: f64, hz: f64, amplitude: f64) -> Samples {
    let frames = (seconds * RATE as f64).round() as usize;
    let data: Vec<f64> = (0..frames)
        .map(|n| {
            let t = n as f64 / RATE as f64;
            amplitude * (std::f64::consts::TAU * hz * t).sin()
        })
        .collect();
    Samples::from_interleaved(data, AudioFormat::new(RATE, 1))
}

/// A block whose amplitude is `levels` on consecutive `segment`-long pieces.
///
/// Not a steady sine on purpose: a signal that never changes level makes the
/// *relative* gate a no-op, and then an agreement test proves only that the
/// absolute path works. This is the shape a real film has — a bed under
/// narration, a title sequence over quiet, a fade out — and it is what exercises
/// the gate that decides which blocks count.
fn levelled(seconds: f64, hz: f64, levels: &[f64]) -> Samples {
    let frames = (seconds * RATE as f64).round() as usize;
    let segment = frames / levels.len();
    let data: Vec<f64> = (0..frames)
        .map(|n| {
            let t = n as f64 / RATE as f64;
            let which = (n / segment.max(1)).min(levels.len() - 1);
            levels[which] * (std::f64::consts::TAU * hz * t).sin()
        })
        .collect();
    Samples::from_interleaved(data, AudioFormat::new(RATE, 1))
}

// ------------------------------------------------------- the coefficients

#[test]
fn k_weighting_at_48k_reproduces_the_published_coefficients() {
    // BS.1770-4 Table 1 and Table 2, at 48 kHz. These are the numbers the
    // standard prints, and they are here because the coefficients are *derived*
    // in `loudness.rs` rather than copied: a derivation that drifts from the
    // standard by a thousandth is a derivation nobody would notice, and it would
    // move every measurement with it.
    let (shelf, rlb) = k_weighting(48_000);

    // Table 1: the pre-filter (high shelf).
    assert_close(shelf.b0, 1.535_124_859_586_97, "shelf b0");
    assert_close(shelf.b1, -2.691_696_189_406_38, "shelf b1");
    assert_close(shelf.b2, 1.198_392_810_852_85, "shelf b2");
    assert_close(shelf.a1, -1.690_659_293_182_41, "shelf a1");
    assert_close(shelf.a2, 0.732_480_774_215_85, "shelf a2");

    // Table 2: the RLB high-pass.
    assert_close(rlb.b0, 1.0, "rlb b0");
    assert_close(rlb.b1, -2.0, "rlb b1");
    assert_close(rlb.b2, 1.0, "rlb b2");
    assert_close(rlb.a1, -1.990_047_454_833_98, "rlb a1");
    assert_close(rlb.a2, 0.990_072_250_366_21, "rlb a2");
}

#[test]
fn the_k_weighting_is_derived_per_rate_not_copied_from_48k() {
    // The reason `loudness.rs` computes the coefficients instead of tabulating
    // them. A 44.1 kHz asset is not a rare input, and reusing 48 kHz numbers on
    // it would shift every measurement.
    let (a48, _) = k_weighting(48_000);
    let (a441, _) = k_weighting(44_100);
    assert!(
        (a48.b0 - a441.b0).abs() > 1e-4,
        "44.1 kHz should not get 48 kHz's coefficients: b0 {} vs {}",
        a441.b0,
        a48.b0
    );
}

#[test]
fn the_gate_block_and_hop_are_the_standards() {
    // 400 ms blocks, 100 ms hop, 75% overlap. The overlap is not a tuning knob:
    // the standard's gated mean is defined over these windows, and a different
    // block length would be a different measurement called the same name.
    assert_eq!(block_length(48_000), 19_200);
    assert_eq!(hop_length(48_000), 4_800);
    assert_eq!(block_length(44_100), 17_640);
    assert_eq!(hop_length(44_100), 4_410);
}

fn assert_close(got: f64, want: f64, what: &str) {
    assert!(
        (got - want).abs() < 1e-6,
        "{what}: computed {got}, BS.1770-4 prints {want}"
    );
}

// ------------------------------------------------- computable expectations

#[test]
fn a_full_scale_997hz_sine_reads_minus_3_01_lufs() {
    // Entirely on paper, and the derivation is the standard's own calibration.
    //
    // BS.1770-4's formula is `l = -0.691 + 10*log10(z)`, where `z` is the mean
    // square of the K-weighted signal. The K-weighting's two biquads together
    // have **+0.691 dB of gain at 997 Hz** — that is the frequency the standard
    // calibrates them on — so the `-0.691` offset exists precisely to cancel it.
    // What survives is the unweighted answer:
    //
    //   l = 10*log10(A^2 / 2) = 20*log10(A) - 3.0103
    //
    // and the whole point of the calibration is that a 997 Hz sine reads its own
    // dBFS. This is checkable against something outside this codebase: **EBU
    // Tech 3341 compliance test 1** is a 997 Hz sine at -23 dBFS whose expected
    // integrated loudness is -23.0 LUFS. The next test asserts exactly that.
    let measured = integrated_lufs(&sine(4.0, 997.0, 1.0)).expect("a 4 s tone is not silence");
    let expected = 20.0 * 1.0_f64.log10() - 3.010_299_956_640_124;
    assert!(
        (measured - expected).abs() < 0.05,
        "full-scale 997 Hz sine measured {measured:.3} LUFS, paper says {expected:.3}"
    );
}

#[test]
fn a_997hz_sine_at_minus_23_dbfs_reads_minus_23_lufs() {
    // **EBU Tech 3341 compliance test 1**, restated as a test. The standard's
    // signal is a 997 Hz sine at -23 dBFS with an expected integrated loudness of
    // -23.0 LUFS.
    //
    // The one thing that has to be got right is that the compliance signal's
    // "-23 dBFS" is an **RMS** level, not a peak. A sine's RMS is `A / sqrt(2)`,
    // so a -23 dBFS RMS sine has a peak amplitude of `sqrt(2) * 10^(-23/20)`,
    // about 0.1001 — a full 3.01 dB above `10^(-23/20)`. Using the peak reading
    // measures -26.0 LUFS, which is arithmetically correct and 3 LU wrong
    // against the standard, and that 3 LU is exactly the same factor the
    // derivation above divides by.
    let amplitude = 2.0_f64.sqrt() * 10.0_f64.powf(-23.0 / 20.0);
    assert!(
        (amplitude - 0.1).abs() < 1e-3,
        "the compliance signal's peak amplitude is {amplitude}, about 0.1"
    );
    let measured = integrated_lufs(&sine(4.0, 997.0, amplitude)).expect("not silence");
    assert!(
        (measured - -23.0).abs() < 0.05,
        "997 Hz at -23 dBFS RMS measured {measured:.3} LUFS, EBU Tech 3341 says -23.0"
    );
}

#[test]
fn a_lower_amplitude_measures_exactly_twenty_log_lower() {
    // 20 dB of amplitude is 20 LU, from the same derivation.
    let loud = integrated_lufs(&sine(4.0, 997.0, 1.0)).expect("measured");
    let quiet = integrated_lufs(&sine(4.0, 997.0, 0.1)).expect("measured");
    let expected_delta = 20.0 * 0.1_f64.log10();
    assert!(
        (quiet - loud - expected_delta).abs() < 0.05,
        "the quieter tone reads {:.3} LU, the louder {:.3}; expected a difference of \
         {expected_delta:.3}",
        quiet - loud,
        loud
    );
    assert!(
        (quiet - -23.010).abs() < 0.05,
        "-20 dBFS measured {quiet:.3} LUFS, paper says -23.010"
    );
}

#[test]
fn a_stereo_sine_of_the_same_amplitude_reads_three_decibels_higher() {
    // Both channels at amplitude A: z = G_L * A^2/2 + G_R * A^2/2 = A^2, against
    // A^2/2 for mono. That is 3.01 dB, and it is the standard's arithmetic
    // rather than a choice — which is why a dual-mono file and a mono file of
    // identical waveform are not the same measurement.
    let mono = integrated_lufs(&sine(4.0, 997.0, 0.25)).expect("measured");
    let interleaved: Vec<f64> = sine(4.0, 997.0, 0.25)
        .data()
        .iter()
        .flat_map(|v| [*v, *v])
        .collect();
    let stereo = integrated_lufs(&Samples::from_interleaved(
        interleaved,
        AudioFormat::new(RATE, 2),
    ))
    .expect("measured");
    assert!(
        (stereo - mono - 3.010_299_956_640_124).abs() < 0.05,
        "stereo {stereo:.3} against mono {mono:.3}: expected exactly +3.010 LU"
    );
}

#[test]
fn a_steady_signal_keeps_every_block_under_both_gates() {
    // A level that never changes makes the relative gate a no-op, so this is
    // also a check that the gate is not dropping blocks it should keep.
    let report = measure(&sine(4.0, 997.0, 0.5));
    // 4 s is 192000 samples; 400 ms blocks at a 100 ms hop is
    // (192000 - 19200) / 4800 + 1 = 37.
    assert_eq!(report.blocks, 37, "400 ms blocks, 100 ms hop, over 4 s");
    assert_eq!(
        report.gated_blocks, 37,
        "a steady signal gates nothing away"
    );
}

// ------------------------------------------------------------- the silence

#[test]
fn digital_silence_measures_as_silence_and_not_as_nan() {
    // The `loudnorm` defect, in one assertion. `loudnorm` on a wholly silent
    // film computes 10*log10(0/0), emits NaN, and the encoder refuses the stream
    // with "Input contains (near) NaN".
    let silent = Samples::silence(48_000 * 2, AudioFormat::new(RATE, 1));
    assert!(silent.is_digital_silence());

    let measured = integrated_lufs(&silent);
    assert_eq!(
        measured, None,
        "silence must be a value a caller can branch on, not an infinity"
    );

    let report = measure(&silent);
    assert!(report.is_silence());
    assert_eq!(
        report.gated_blocks, 0,
        "no block survived the absolute gate"
    );
    assert!(report.blocks > 0, "blocks were still considered");
    assert!(
        report.weighted_peak == 0.0 && report.weighted_peak.is_finite(),
        "a silent stream weighs 0, not NaN"
    );
}

#[test]
fn ebur128s_silence_convention_is_carried_here_too() {
    // `ebur128` prints -70.0 for a stream under its absolute gate, and
    // `film_media::detect::parse_ebur128` filters on `<= -69.0` to recognise it.
    // Carrying the number means a comparison against the gate never has a magic
    // -70 in it.
    assert_eq!(SILENCE_LUFS, -70.0);
    assert_eq!(ABSOLUTE_GATE_LUFS, -70.0);
    assert_eq!(film_media::detect::parse_ebur128("I: -70.0 LUFS"), None);
}

#[test]
fn an_empty_stream_is_silence_rather_than_a_panic() {
    let empty = Samples::silence(0, AudioFormat::new(RATE, 2));
    assert_eq!(integrated_lufs(&empty), None);
    assert_eq!(measure(&empty).blocks, 0);
}

#[test]
fn normalising_silence_applies_nothing_and_leaves_it_silent() {
    // The behaviour `loudnorm` does not have. A silent film must come out the
    // other side still silent, still the right length, and with no NaN anywhere
    // in it — because the encoder refuses NaN.
    let mut silent = Samples::silence(48_000, AudioFormat::new(RATE, 2));
    let before = silent.frames();

    let result = normalise(&mut silent, -14.0).expect("a silent target is legal");

    assert!(!result.applied, "nothing to normalise");
    assert_eq!(result.gain_db, 0.0, "not an infinite gain");
    assert_eq!(result.measured_lufs, None);
    assert!(silent.is_digital_silence());
    assert_eq!(silent.frames(), before, "silence keeps its length");
    assert!(
        silent.data().iter().all(|v| v.is_finite()),
        "no sample may become NaN or infinity on the way to the encoder"
    );
}

#[test]
fn normalising_hits_the_target() {
    let mut samples = levelled(6.0, 440.0, &[0.9, 0.2, 0.6, 0.05]);
    let target = -16.0;

    let result = normalise(&mut samples, target).expect("a normal target is legal");
    assert!(result.applied);
    let applied = result.measured_lufs.expect("a real signal measures");
    assert!(
        (result.gain_db - (target - applied)).abs() < 1e-9,
        "gain {} for a signal measured at {applied}",
        result.gain_db
    );

    let after = integrated_lufs(&samples).expect("still not silence");
    assert!(
        (after - target).abs() < 0.01,
        "aimed at {target}, landed at {after:.3}"
    );
    assert_eq!(result.peak_after, samples.peak());
}

#[test]
fn a_non_finite_loudness_target_is_refused() {
    let mut samples = sine(1.0, 440.0, 0.5);
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let error = support::expect_error(normalise(&mut samples, bad));
        assert!(
            matches!(error, film_exec::ExecError::BadLoudnessTarget { .. }),
            "expected BadLoudnessTarget for {bad}, got {error:?}"
        );
    }
}

// ------------------------------------------- agreement with the real gate

#[test]
fn a_real_file_measures_the_same_through_ebur128() {
    // **The agreement pin.** ffmpeg's `ebur128` is what the quality gate runs, and
    // this is the number that decides whether a film can pass its own gate.
    let Some(ffmpeg) = require_ffmpeg() else {
        return;
    };
    let _ = ffmpeg;
    let dir = scratch("audio_loudness");

    // Real material, not a steady tone: three tones with a level envelope that
    // falls 15 dB and comes back, so the relative gate has to do real work and
    // the two implementations have to agree about *which* blocks survived it.
    let material = {
        let base = levelled(8.0, 220.0, &[0.8, 0.3, 0.05, 0.5]);
        let second = sine(8.0, 1_000.0, 0.04);
        let third = sine(8.0, 3_000.0, 0.02);
        let mut data = vec![0.0f64; base.frames() * 2];
        for n in 0..base.frames() {
            data[n * 2] = base.data()[n] + second.data()[n] + third.data()[n];
            data[n * 2 + 1] = base.data()[n] + second.data()[n] * 0.5;
        }
        Samples::from_interleaved(data, AudioFormat::new(RATE, 2))
    };

    // `pcm_f32le` in a WAV, so the file round-trips our own f64 samples without
    // a 16-bit step in between. The comparison is then about the *measurement*,
    // not about quantisation noise.
    let path = dir.join("material.wav");
    codec::encode(&material, &path, "pcm_f32le").expect("the fixture encodes");

    // Our measurement, on the same bytes the gate will read.
    let decoded = codec::decode(&path, AudioFormat::new(RATE, 2)).expect("the fixture decodes");
    let ours = integrated_lufs(&decoded).expect("the fixture is not silent");

    // The gate's measurement, by the gate's own function.
    let theirs = film_media::detect::measure_loudness(&path)
        .expect("ebur128 ran")
        .expect("ebur128 reported a value, so the file is not silent");

    // Tolerance: 0.1 LU, which is the tightest honest number available here.
    // `parse_ebur128` reads a value ffmpeg printed to **one decimal place**, so
    // the gate's own number already carries up to 0.05 LU of print quantisation;
    // demanding better of it than it can represent would be testing ffmpeg's
    // formatting. 0.1 LU is a tenth of the 1.0 LU the project is willing to
    // ship, which is what makes the claim "the gate and the kernel measure the
    // same thing" true rather than approximately true.
    assert!(
        (ours - theirs).abs() <= 0.1,
        "ours {ours:.3} LUFS against ebur128 {theirs:.3} LUFS, a difference of {:.3} LU. \
         Above 0.1 LU the kernel and the gate are measuring different things, and a film \
         can fail its own loudness gate while the audio is correct.",
        (ours - theirs).abs()
    );
    println!("ebur128 agreement: ours {ours:.3} LUFS, ebur128 {theirs:.3} LUFS");
}

#[test]
fn a_silent_file_is_silent_through_both_measurements() {
    // The other half of the agreement: the two implementations must *also* agree
    // that there is nothing there. `measure_loudness` returns `None` for silence
    // and so must we, or a silent film would be normalised towards a number
    // ffmpeg never reported.
    let Some(_) = require_ffmpeg() else {
        return;
    };
    let dir = scratch("audio_loudness_silent");
    let path = dir.join("silent.wav");

    let silent = Samples::silence(48_000 * 2, AudioFormat::new(RATE, 1));
    codec::encode(&silent, &path, "pcm_s16le").expect("silence encodes");

    assert!(silent.is_digital_silence());
    assert_eq!(integrated_lufs(&silent), None);
    assert_eq!(
        film_media::detect::measure_loudness(&path).expect("ebur128 ran"),
        None,
        "ebur128's -70 floor is what `None` means on our side"
    );
}

#[test]
fn the_encode_decode_round_trip_preserves_a_real_measurement() {
    // Guards the fixture path the agreement test depends on: if `codec` narrowed
    // to `f32` wrongly, or dropped a channel, every number above would move and
    // the agreement would be measuring the codec rather than the loudness path.
    let Some(_) = require_ffmpeg() else {
        return;
    };
    let dir = scratch("audio_loudness_roundtrip");
    let path = dir.join("tone.wav");

    let original = sine(3.0, 997.0, 0.5);
    let before = integrated_lufs(&original).expect("measured");
    codec::encode(&original, &path, "pcm_f32le").expect("encodes");

    let decoded = codec::decode(&path, AudioFormat::new(RATE, 1)).expect("decodes");
    assert_eq!(decoded.frames(), original.frames(), "the length survives");
    assert_eq!(decoded.channels(), 1);
    assert_eq!(decoded.sample_rate(), RATE);

    let after = integrated_lufs(&decoded).expect("measured");
    assert!(
        (before - after).abs() < 0.01,
        "the f64 -> f32 -> f64 round trip moved loudness by {:.4} LU",
        (before - after).abs()
    );
}

#[test]
fn decoding_a_file_with_no_audio_stream_is_an_error_not_a_silent_stream() {
    // An asset with no audio is a caller mistake, not silence. Silence is a
    // decision (`Bed::silent`) and this is a failure, and conflating them is how
    // a film ends up quietly missing a bed.
    let Some(_) = require_ffmpeg() else {
        return;
    };
    let dir = scratch("audio_loudness_noaudio");
    let path = dir.join("video-only.mkv");
    support::run_ffmpeg(&[
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=64x64:rate=24:duration=1",
        "-c:v",
        "ffv1",
        "-pix_fmt",
        "yuv420p",
        path.to_str().expect("a path"),
    ]);

    let error = support::expect_error(codec::decode(&path, AudioFormat::new(RATE, 1)));
    assert!(
        matches!(error, film_exec::ExecError::ToolFailed { .. }),
        "expected a ToolFailed from ffmpeg, got {error:?}"
    );
}

#[test]
fn a_sine_stays_a_sine_through_the_file() {
    // One more property of the fixture path: the waveform itself, not just its
    // loudness. A decoder that resampled or half-shifted the signal would keep
    // the loudness roughly right and be wrong, which is exactly the kind of fault
    // a single number cannot see.
    let Some(_) = require_ffmpeg() else {
        return;
    };
    let dir = scratch("audio_loudness_waveform");
    let path = dir.join("tone.wav");

    let original = sine(1.0, 440.0, 0.5);
    codec::encode(&original, &path, "pcm_f32le").expect("encodes");
    let decoded = codec::decode(&path, AudioFormat::new(RATE, 1)).expect("decodes");

    assert_eq!(decoded.frames(), original.frames());
    for n in (0..decoded.frames()).step_by(997) {
        let want = original.sample(n, 0);
        let got = decoded.sample(n, 0);
        assert!(
            (want - got).abs() < 1e-6,
            "sample {n} moved from {want} to {got}"
        );
    }
}

#[test]
fn the_decode_range_helper_reads_only_the_clip_span() {
    // `atrim`, as arithmetic: a clip's source range becomes a seek and a
    // duration. Two seconds out of an eight-second file should come back as two
    // seconds' worth of samples and no more.
    let Some(_) = require_ffmpeg() else {
        return;
    };
    let dir = scratch("audio_loudness_range");
    let path = dir.join("eight.wav");

    let whole = sine(8.0, 440.0, 0.5);
    codec::encode(&whole, &path, "pcm_f32le").expect("encodes");

    let slice = codec::decode_range(&path, 2.0, Some(4.0), AudioFormat::new(RATE, 1))
        .expect("the range decodes");
    let expected = 2 * RATE as usize;
    assert!(
        (slice.frames() as i64 - expected as i64).abs() <= 1,
        "2 s of audio came back as {} samples, expected about {expected}",
        slice.frames()
    );
    assert!(
        slice.frames() < whole.frames() / 2,
        "a trimmed read must be shorter than the file"
    );
}

#[test]
fn a_backwards_source_range_is_refused() {
    let error = support::expect_error(codec::decode_range(
        Path::new("does-not-matter.wav"),
        4.0,
        Some(1.0),
        AudioFormat::new(RATE, 1),
    ));
    assert!(
        matches!(error, film_exec::ExecError::BadAudioRange { .. }),
        "expected BadAudioRange, got {error:?}"
    );
}
