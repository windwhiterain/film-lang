//! The whole audio path, end to end, on a real file.
//!
//! `decode -> trim -> stretch -> automate -> mix -> normalise -> encode`, and
//! then the question that decides whether any of it was worth doing: **does the
//! rendered file pass the `loudness` gate?**
//!
//! The gate is not this crate's to satisfy — it re-measures the encoded file
//! with `ebur128` and compares against `film.audio.integrated_lufs` with a 1.0 LU
//! tolerance. So this file's assertions are made with the gate's own functions,
//! and a film that is 0.3 LU from its target here is 0.3 LU from passing in
//! production. Everything upstream is only correct if this is.

mod support;

use std::path::Path;

use film_exec::audio::loudness::{integrated_lufs, normalise};
use film_exec::audio::{
    AudioFormat, Bed, GainCurve, Samples, codec, mix, samples_for_frames, stretch,
};
use film_ir::{Fps, Frame};

use support::{require_ffmpeg, run_ffmpeg, scratch};

const RATE: u32 = 48_000;
const FPS: Fps = Fps { num: 24, den: 1 };

fn format_of(channels: usize) -> AudioFormat {
    AudioFormat::new(RATE, channels)
}

/// A real 8-second stereo file: a tone, a second tone, and pink noise.
///
/// Not a steady sine, because the interesting part of the loudness path is the
/// **relative** gate, and a signal that never changes level never exercises it.
/// Noise and two tones also mean the waveform has no period, so nothing in this
/// file can pass by finding a periodicity that happens to survive.
fn make_source(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("source.wav");
    run_ffmpeg(&[
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:duration=8:sample_rate=48000",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=997:duration=8:sample_rate=48000",
        "-f",
        "lavfi",
        "-i",
        "anoisesrc=d=8:c=pink:r=48000:a=0.08",
        "-filter_complex",
        "[0:a]volume=0.5[a0];[1:a]volume=0.3[a1];[2:a]volume=1.0[a2];\
         [a0][a1][a2]amix=inputs=3:normalize=0,tremolo=f=3:d=0.5[out]",
        "-map",
        "[out]",
        "-ac",
        "2",
        "-c:a",
        "pcm_s16le",
        path.to_str().expect("a path"),
    ]);
    path
}

/// A contiguous slice of a decoded block, as a bed's own samples.
fn slice(source: &Samples, from: usize, to: usize) -> Samples {
    let channels = source.channels();
    Samples::from_interleaved(
        source.data()[from * channels..to * channels].to_vec(),
        source.format(),
    )
}

/// Root mean square over a slice, the level comparison for uncorrelated beds.
fn rms(data: &[f64]) -> f64 {
    (data.iter().map(|v| v * v).sum::<f64>() / data.len() as f64).sqrt()
}

/// The full path, run on a real file, ending at the gate's own verdict.
fn render_the_path(target_lufs: f64) -> (std::path::PathBuf, f64, f64) {
    let dir = scratch("audio_roundtrip");
    let source_path = make_source(&dir);

    // 1. Decode to f64 samples. No filter, no graph — ffmpeg is a demuxer here.
    let source = codec::decode(&source_path, format_of(2)).expect("the source decodes");
    assert!(source.frames() > 380_000, "8 s at 48 kHz is 384000 samples");
    assert_eq!(source.channels(), 2);
    assert_eq!(source.sample_rate(), RATE);
    assert!(!source.is_digital_silence(), "the fixture is not silence");

    // 2. Trim: a clip's source range, by sample. The first two seconds.
    let clip_frames = 48i64; // 2 s at 24 fps
    let clip_samples = samples_for_frames(clip_frames, FPS, RATE) as usize;
    let trimmed = slice(&source, 0, clip_samples);
    assert_eq!(trimmed.frames(), 96_000);

    // 3. Speed: the same clip again, twice as fast, so it occupies one second.
    // 2.0 is inside `atempo`'s legal window, so this is the case the old
    // renderer also handled — it is here to prove the arithmetic composes.
    let fast_frames = (clip_frames as f64 / 2.0).ceil() as i64;
    let mut ducked = stretch(&trimmed, 2.0).expect("2.0x is legal");
    assert_eq!(
        ducked.frames() as i64,
        samples_for_frames(fast_frames, FPS, RATE)
    );

    // 4. Automate: a duck on the fast clip, exactly the thing the IR could not
    // express before.
    let mut duck = GainCurve::from_decibels(film_ir::Curve::new(
        film_ir::Timebase::Timeline,
        film_ir::Interp::Linear,
        vec![
            film_ir::KeyValue {
                at: Frame(0),
                value: 0.0,
            },
            film_ir::KeyValue {
                at: Frame(6),
                value: -9.0,
            },
            film_ir::KeyValue {
                at: Frame(12),
                value: 0.0,
            },
        ],
    ));
    duck.apply(&mut ducked, Frame(0), FPS)
        .expect("a finite duck");

    // 5. Mix: a music bed under a narration-ish clip, plus a silent gap, which
    // is the shape the mixer has to get right.
    let timeline = Frame(48);
    let mut loud_bed = Bed::new(
        "music",
        Frame(0),
        slice(&source, 96_000, 96_000 + clip_samples),
    );
    loud_bed.gain = GainCurve::decibels(-8.0);
    let beds = vec![
        loud_bed,
        Bed::silent(
            "gap",
            Frame(24),
            samples_for_frames(12, FPS, RATE) as usize,
            format_of(2),
        ),
        Bed::new("narration", Frame(24), ducked),
    ];
    let (mixed, report) = mix(&beds, timeline, FPS, format_of(2)).expect("the beds fit");
    assert_eq!(mixed.frames(), samples_for_frames(48, FPS, RATE) as usize);
    assert_eq!(report.samples, mixed.frames());
    assert_eq!(
        report.beds, 3,
        "all three beds occupy the timeline — a silent one included, because \
         holding a length is the whole point of it"
    );

    // 6. Normalise to the IR's target.
    let mut out = mixed;
    let normalisation = normalise(&mut out, target_lufs).expect("a legal target");
    assert!(normalisation.applied, "real audio is normalised");
    assert!(normalisation.measured_lufs.is_some());

    // 7. Encode, as a codec.
    let out_path = dir.join("rendered.mkv");
    codec::encode(&out, &out_path, "pcm_s16le").expect("the mixdown encodes");

    // The gate's verdict, measured on the file.
    let measured = film_media::detect::measure_loudness(&out_path)
        .expect("ebur128 ran")
        .expect("the rendered file is not silent");
    (
        out_path,
        measured,
        normalisation.measured_lufs.expect("measured"),
    )
}

#[test]
fn the_rendered_file_passes_the_loudness_gate() {
    // **The acceptance condition for this phase.** The gate's own measurement
    // function, on the file we actually wrote, against the IR's own target and
    // the gate's own 1.0 LU tolerance.
    let Some(_) = require_ffmpeg() else {
        return;
    };
    // `film_ir::AudioTarget::default()` is what an IR that says nothing resolves
    // to, and it is the number `gates::loudness_gate` compares against.
    let target = film_ir::AudioTarget::default().integrated_lufs;
    assert_eq!(target, -14.0, "the IR's default target");

    let (path, measured, before) = render_the_path(target);
    let delta = (measured - target).abs();
    println!(
        "loudness gate: mixed at {before:.2} LUFS, encoded file measures {measured:.2} LUFS \
         against a {target:.1} target, {delta:.3} LU away (tolerance 1.0)"
    );
    assert!(
        delta <= 1.0,
        "the encoded file is {delta:.3} LU from its target and would fail the `loudness` gate"
    );
    // Much tighter than the gate needs, and it should be: 16-bit quantisation
    // on a signal measured at -14 LUFS moves the number by well under 0.01.
    assert!(
        delta < 0.1,
        "16-bit PCM should not move the measurement by {delta:.3} LU"
    );
    assert!(path.exists());
}

#[test]
fn the_two_measurements_agree_end_to_end_not_just_on_a_fixture() {
    // The same agreement `audio_loudness.rs` pins on a fixture, re-checked here
    // on a file that went through the whole path — decode, trim, stretch, duck,
    // mix, normalise, encode. If any stage moved the signal in a way the two
    // implementations read differently, this is where it shows.
    let Some(_) = require_ffmpeg() else {
        return;
    };
    let (path, theirs, _) = render_the_path(-14.0);

    // Re-read the file into f64 and measure it our way.
    let decoded = codec::decode(&path, format_of(2)).expect("the rendered file decodes");
    let ours = integrated_lufs(&decoded).expect("not silence");
    let delta = (ours - theirs).abs();
    println!("end-to-end agreement: ours {ours:.3}, ebur128 {theirs:.3}, {delta:.3} LU");
    assert!(
        delta <= 0.1,
        "after the full path, ours {ours:.3} against ebur128 {theirs:.3} LUFS"
    );
}

#[test]
fn the_rendered_file_holds_the_pictures_length() {
    // The property that keeps a film in sync, checked on the file rather than in
    // memory: the audio written out is exactly as long as the picture.
    let Some(_) = require_ffmpeg() else {
        return;
    };
    let dir = scratch("audio_roundtrip_length");
    let source_path = make_source(&dir);

    let source = codec::decode(&source_path, format_of(2)).expect("decodes");
    let timeline = Frame(48); // 2 s
    let bed = Bed::new("bed", Frame(0), slice(&source, 0, 96_000));
    let (mixed, _) = mix(&[bed], timeline, FPS, format_of(2)).expect("fits");

    let out = dir.join("two-seconds.mkv");
    codec::encode(&mixed, &out, "pcm_s16le").expect("encodes");

    // Ask the container how long the audio stream is, in samples, and compare
    // with the picture's own frame count. This is the measurement the old
    // `av_drift` gate could not make, because it compared a demuxer's duration
    // against a frame count.
    let decoded = codec::decode(&out, format_of(2)).expect("decodes back");
    assert_eq!(
        decoded.frames(),
        mixed.frames(),
        "PCM round trip is length-exact"
    );
    assert_eq!(
        decoded.frames() as i64,
        samples_for_frames(timeline.0, FPS, RATE),
        "the audio is exactly the picture's length"
    );
    assert_eq!(decoded.channels(), 2, "and it is still stereo");
}

#[test]
fn a_lossy_codec_still_passes_the_gate() {
    // The realistic case. AAC is what `film_ir::Output::audio_codec` defaults to
    // in practice, and it is not transparent — so the question is whether the
    // *verdict* survives the codec, not whether the bytes do.
    let Some(_) = require_ffmpeg() else {
        return;
    };
    let dir = scratch("audio_roundtrip_lossy");
    let source_path = make_source(&dir);

    let source = codec::decode(&source_path, format_of(2)).expect("decodes");
    let timeline = Frame(48);
    let (mut mixed, _) = mix(
        &[Bed::new("bed", Frame(0), slice(&source, 0, 96_000))],
        timeline,
        FPS,
        format_of(2),
    )
    .expect("fits");
    normalise(&mut mixed, -14.0).expect("legal");

    let out = dir.join("aac.m4a");
    codec::encode(&mixed, &out, "aac").expect("AAC encodes");

    let measured = film_media::detect::measure_loudness(&out)
        .expect("ebur128 ran")
        .expect("not silent");
    println!("after AAC: {measured:.2} LUFS against a -14.0 target");
    assert!(
        (measured - -14.0).abs() <= 1.0,
        "AAC moved the measurement to {measured:.2}, past the gate's 1.0 LU tolerance"
    );
}

#[test]
fn a_silent_film_encodes_to_a_silent_file_and_the_gate_says_so() {
    // The `loudnorm` NaN defect, all the way through a real encoder. A film with
    // no audible content must produce a valid, silent file — not a rejected
    // stream saying "Input contains (near) NaN".
    let Some(_) = require_ffmpeg() else {
        return;
    };
    let dir = scratch("audio_roundtrip_silent");
    let out = dir.join("silent.mkv");

    let timeline = Frame(24);
    let beds = vec![Bed::silent(
        "silent",
        Frame(0),
        samples_for_frames(24, FPS, RATE) as usize,
        format_of(2),
    )];
    let (mut mixed, _) = mix(&beds, timeline, FPS, format_of(2)).expect("fits");
    assert!(mixed.is_digital_silence());

    let normalisation = normalise(&mut mixed, -14.0).expect("a legal target");
    assert!(!normalisation.applied, "silence is not normalised");
    assert!(
        mixed.data().iter().all(|v| v.is_finite()),
        "no NaN anywhere"
    );

    codec::encode(&mixed, &out, "pcm_s16le").expect("silence encodes");
    assert!(out.exists(), "the encoder accepted the stream");

    // The gate reports "cannot measure" rather than a wrong number, which is the
    // honest outcome and is a `Warning`, not a failure.
    assert_eq!(
        film_media::detect::measure_loudness(&out).expect("ebur128 ran"),
        None
    );
    // And reading it back is still silence of the right length.
    let back = codec::decode(&out, format_of(2)).expect("decodes");
    assert!(back.is_digital_silence());
    assert_eq!(back.frames(), mixed.frames(), "and the length held");
}

#[test]
fn nineteen_beds_mix_and_the_result_is_their_sum_not_their_mean() {
    // The regression, once more, at the scale and through a real file. If any
    // layer of the path divided by the number of beds, the loudness of this
    // render would be about 25.6 dB low and the level would ramp across the
    // film.
    let Some(_) = require_ffmpeg() else {
        return;
    };
    let dir = scratch("audio_roundtrip_nineteen");
    let source_path = make_source(&dir);
    let source = codec::decode(&source_path, format_of(2)).expect("decodes");

    // 19 beds, each one second, staggered by half a second, so the last one ends
    // at frame 18 * 12 + 24.
    let each = samples_for_frames(24, FPS, RATE) as usize;
    let timeline = Frame(18 * 12 + 24);
    let beds: Vec<Bed> = (0..19)
        .map(|i| {
            let mut bed = Bed::new(format!("bed{i}"), Frame(i * 12), slice(&source, 0, each));
            bed.gain = GainCurve::decibels(-20.0);
            bed
        })
        .collect();
    let (mut mixed, report) = mix(&beds, timeline, FPS, format_of(2)).expect("all fit");
    assert_eq!(report.beds, 19);

    // # The proof: the sum, computed by hand
    //
    // Every bed reads the *same* slice of the source, at a known timeline offset,
    // at a known gain. So the correct mix over any region can be written out
    // longhand and compared. This is the assertion that does not need a
    // correlation model, a tolerance, or an argument about how pink noise
    // behaves: if `mix` divided by the active count anywhere, every one of these
    // numbers would be 19x smaller.
    let from = samples_for_frames(9 * 12, FPS, RATE) as usize;
    let to = samples_for_frames(9 * 12 + 12, FPS, RATE) as usize;
    let gain = 10.0_f64.powf(-20.0 / 20.0);
    let mut hand: Vec<f64> = vec![0.0; (to - from) * 2];
    for i in 0..19 {
        let start = samples_for_frames(i * 12, FPS, RATE) as usize;
        // This bed's sample `j` lands at timeline sample `start + j`.
        let lo = from.saturating_sub(start);
        let hi = each.min(to.saturating_sub(start));
        for j in lo..hi {
            for c in 0..2 {
                hand[(start + j - from) * 2 + c] += gain * source.sample(j, c);
            }
        }
    }
    for n in from..to {
        for c in 0..2 {
            let got = mixed.sample(n, c);
            let want = hand[(n - from) * 2 + c];
            assert!(
                (got - want).abs() < 1e-15,
                "sample {n} channel {c}: the mixer produced {got}, the hand-computed \
                 sum is {want}. A dividing mixer would have given {}.",
                want / 19.0
            );
        }
    }

    // And the human-readable consequence: the level rises as beds arrive. A
    // mixer that divided by the active count would give the *same* RMS at both
    // points — that equality is the +37.9 dB ramp, measured.
    //
    // The factor is a property of the fixture, not of the mixer: these are
    // time-shifted copies of the same pink-noise source, so the beds are
    // positively correlated and the sum grows by much less than 19. The
    // assertion is the one thing that holds for any input — the level goes up.
    let early = rms(&mixed.data()[0..samples_for_frames(12, FPS, RATE) as usize * 2]);
    let crowded = rms(&mixed.data()[from * 2..to * 2]);
    let ratio = crowded / early;
    println!(
        "19 beds: RMS with 1 bed live {early:.6}, with 19 live {crowded:.6}, {ratio:.3}x. \
         An `amix normalize=1` mixer would have given exactly 1.000x."
    );
    assert!(
        ratio > 1.2,
        "the level should rise as beds arrive; it rose by only {ratio:.3}x, and an \
         `amix normalize=1` would have given exactly 1.000x"
    );
    assert!(
        ratio < 19.0,
        "and certainly not beyond the arithmetic sum of 19 beds"
    );

    // It survives normalisation and a real encode.
    normalise(&mut mixed, -14.0).expect("legal");
    let out = dir.join("nineteen.mkv");
    codec::encode(&mixed, &out, "pcm_s16le").expect("encodes");
    let measured = film_media::detect::measure_loudness(&out)
        .expect("ebur128 ran")
        .expect("not silent");
    assert!(
        (measured - -14.0).abs() <= 1.0,
        "the nineteen-bed mix lands at {measured:.2} LUFS"
    );
    println!("nineteen beds: {measured:.2} LUFS against a -14.0 target");
}
