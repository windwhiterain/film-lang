//! The mix: summing, and silence holding its length.
//!
//! The defect under test is real and measured. The old renderer used ffmpeg's
//! `amix` with its default `normalize=1`, which divides by the number of inputs
//! *currently carrying signal*. `adelay` staggered the onsets, so that count
//! walked from 1 to 19 and back across a 258 s film, and every surviving bed was
//! divided down as it went: **+37.9 dB of level ramp**, exit code 0, valid file,
//! and a loudness gate reading one number for the whole film.
//!
//! So these tests are not checking that the arithmetic adds up. They are checking
//! that **adding a bed does not change what the other beds sound like**, which is
//! the property whose absence produced the ramp.
//!
//! # A note on units, which is a real trap
//!
//! A bed's length is a **sample** count and the timeline's is a **frame** count,
//! and at 48 kHz / 24 fps one frame is 2000 samples. Every expectation below
//! goes through [`samples_for_frames`] rather than reusing a number, because a
//! test that confuses the two would still pass while hiding an off-by-2000 in
//! the mix — and an off-by-2000 in the mix is a gap of 41.7 ms of audio.

mod support;

use film_exec::ExecError;
use film_exec::audio::{
    AudioFormat, Bed, GainCurve, Samples, frames_for_samples, mix, samples_for_frames,
};
use film_ir::{Fps, Frame};

use support::expect_error;

const RATE: u32 = 48_000;
const FPS: Fps = Fps { num: 24, den: 1 };

fn format_of(channels: usize) -> AudioFormat {
    AudioFormat::new(RATE, channels)
}

/// Timeline frames as samples, always through the real conversion.
fn at(frames: i64) -> usize {
    samples_for_frames(frames, FPS, RATE) as usize
}

/// A constant-amplitude mono block. Mono so every expected value is one number
/// rather than one number per channel, and so a mistake shows up as a value
/// rather than as a channel that is subtly wrong.
fn tone(samples: usize, amplitude: f64) -> Samples {
    Samples::from_interleaved(vec![amplitude; samples], format_of(1))
}

/// A bed of `frames` timeline frames' worth of constant amplitude.
fn bed_of_frames(id: &str, at_frame: i64, frames: i64, amplitude: f64) -> Bed {
    Bed::new(id, Frame(at_frame), tone(at(frames), amplitude))
}

// -------------------------------------------------------------- summing

#[test]
fn two_beds_mix_to_their_sum() {
    // Paper: 0.25 + 0.5 = 0.75. Nothing divides.
    let frames = 100;
    let beds = vec![
        bed_of_frames("a", 0, frames, 0.25),
        bed_of_frames("b", 0, frames, 0.5),
    ];
    let (mixed, report) = mix(&beds, Frame(frames), FPS, format_of(1)).expect("a mix");

    assert_eq!(mixed.frames(), at(frames), "the mix covers the timeline");
    for n in [0, 1, 999, at(frames) - 1] {
        assert!(
            (mixed.sample(n, 0) - 0.75).abs() < 1e-12,
            "sample {n} is {} not 0.75",
            mixed.sample(n, 0)
        );
    }
    assert_eq!(report.beds, 2);
    assert!((report.peak - 0.75).abs() < 1e-12);
}

#[test]
fn a_third_bed_does_not_change_the_first_two() {
    // The whole regression, in its smallest form. A and B alone give 0.75
    // everywhere. Adding C must leave every sample of A+B at 0.75 *before* C
    // arrives, and at 0.75 + 0.125 after. Under `amix normalize=1` this fails
    // immediately, because three inputs would divide 0.75 by three.
    let half = 50;
    let a = bed_of_frames("a", 0, 100, 0.25);
    let b = bed_of_frames("b", 0, 100, 0.5);
    let c = Bed::new("c", Frame(half), tone(at(50), 0.125));

    let (two, _) = mix(&[a.clone(), b.clone()], Frame(100), FPS, format_of(1)).expect("two beds");
    let (three, _) = mix(&[a, b, c], Frame(100), FPS, format_of(1)).expect("three beds");

    for n in 0..at(half) {
        assert_eq!(
            two.sample(n, 0),
            three.sample(n, 0),
            "sample {n} moved when a third bed was added"
        );
    }
    for n in at(half)..at(100) {
        let expected = 0.75 + 0.125;
        assert!(
            (three.sample(n, 0) - expected).abs() < 1e-12,
            "sample {n} is {} not {expected}",
            three.sample(n, 0)
        );
    }
}

#[test]
fn a_beds_level_does_not_depend_on_how_many_beds_are_active() {
    // The +37.9 dB ramp, as a test. Nineteen beds, staggered by half a second
    // each, each ten seconds long so that the whole cast really is alive at the
    // same time near the end.
    //
    // Under `amix normalize=1` the level where all nineteen are active is
    // 20*log10(1/19) = -25.6 dB below the level where one is. Here the first bed
    // is bit-identical at both points, because summation never consults a count.
    const BEDS: i64 = 19;
    let stagger = 12; // 0.5 s at 24 fps
    let each = 240; // 10 s each, so every bed overlaps every other

    let beds: Vec<Bed> = (0..BEDS)
        .map(|i| bed_of_frames(&format!("bed{i}"), i * stagger, each, 0.5))
        .collect();
    // The timeline has to reach the end of the last bed: bed 18 starts at
    // 18 * 12 = 216 and runs 240 frames, so the film is 456 frames long.
    let timeline = Frame((BEDS - 1) * stagger + each);
    let (mixed, report) = mix(&beds, timeline, FPS, format_of(1)).expect("a mix");

    assert_eq!(report.beds, BEDS as usize, "all nineteen contributed");

    // The first sample: one bed, 0.5.
    let alone = mixed.sample(0, 0);
    assert!(
        (alone - 0.5).abs() < 1e-12,
        "the first sample is {alone} not 0.5"
    );

    // The frame where all nineteen overlap. Bed 18 starts at 18 * 12 = 216 and
    // bed 0 is 240 frames long, so at frame 216 every bed is alive. The sum
    // there is exactly nineteen times one bed, and a dividing mixer would put
    // 0.5 — the same number, for a completely different reason.
    let all_live = at(216);
    let crowded = mixed.sample(all_live, 0);
    assert!(
        (crowded - 9.5).abs() < 1e-9,
        "with {BEDS} beds live the level is {crowded}, expected 9.5 (= {BEDS} x 0.5). \
         A dividing mixer would give 0.5"
    );

    // The ratio across the film is the number of beds, exactly. Not 1.0, which
    // is what a normalising mixer gives you.
    let ratio = crowded / alone;
    assert!(
        (ratio - BEDS as f64).abs() < 1e-9,
        "the level ramp is {ratio}x, expected exactly {BEDS}x from a summing mixer"
    );

    // The defect's own figure, for the record. This is what `amix normalize=1`
    // produced between the same two points.
    let old_ramp_db = 20.0 * (1.0f64 / BEDS as f64).log10();
    assert!(
        old_ramp_db < -25.0,
        "the recorded old-renderer ramp was about -25.6 dB of level loss, \
         and the +37.9 dB figure in SPEC §7.1 is the same defect measured on a real film"
    );
}

#[test]
fn a_beds_gain_is_applied_per_bed_and_multiplies_its_own_samples_only() {
    let mut quiet = bed_of_frames("a", 0, 10, 1.0);
    quiet.gain = GainCurve::decibels(-6.0);
    let silent = bed_of_frames("b", 0, 10, 0.0);

    let (mixed, _) = mix(&[quiet, silent], Frame(10), FPS, format_of(1)).expect("a mix");
    // 10^(-6/20) = 0.5011872336272722
    let expected = 10.0_f64.powf(-6.0 / 20.0);
    assert!(
        (mixed.sample(at(5), 0) - expected).abs() < 1e-12,
        "got {}, expected 10^(-6/20) = {expected}",
        mixed.sample(at(5), 0)
    );
}

// -------------------------------------------------------------- silence

#[test]
fn silence_holds_its_length() {
    // A silent clip is zeros of a declared length, not an absent stream. Drop
    // the stream instead and everything after the gap slides earlier, so the
    // picture's last frame ends up playing over air.
    let frames = 48;
    let bed = Bed::silent("quiet", Frame(24), at(frames), format_of(2));
    assert_eq!(
        bed.samples.frames(),
        at(frames),
        "48 declared frames of zeros"
    );
    assert!(bed.samples.is_digital_silence());
    for n in 0..at(frames) {
        for c in 0..2 {
            assert_eq!(bed.samples.sample(n, c), 0.0, "frame {n} channel {c}");
        }
    }
    // And the length is the timeline length, on the film's own clock.
    assert_eq!(bed.end(FPS).0, 24 + frames);
}

#[test]
fn the_mixed_stream_is_exactly_the_timeline_length() {
    // Silence, sound and a gap, over a 3-second programme.
    let timeline = Frame(72); // 3 s at 24 fps
    let beds = vec![
        bed_of_frames("lead", 0, 24, 0.5),
        Bed::silent("bed-under-narration", Frame(24), at(48), format_of(1)),
        bed_of_frames("tail", 48, 24, 0.25),
    ];
    let (mixed, report) = mix(&beds, timeline, FPS, format_of(1)).expect("a mix");

    // 72 frames at 24 fps is 3 s, which at 48 kHz is exactly 144000 samples.
    assert_eq!(samples_for_frames(72, FPS, RATE), 144_000);
    assert_eq!(
        mixed.frames(),
        144_000,
        "the mix is the timeline, in samples"
    );
    assert_eq!(report.samples, 144_000);

    // The gap is still there as a gap, and its boundaries land on the frame.
    // The lead occupies timeline frames [0, 24), the silence [24, 48), the tail
    // [48, 72) — so the sample index of each boundary is that frame's own index.
    assert_eq!(mixed.sample(at(0), 0), 0.5, "the lead starts on frame 0");
    assert_eq!(
        mixed.sample(at(23), 0),
        0.5,
        "the lead is still playing on frame 23"
    );
    assert_eq!(mixed.sample(at(24), 0), 0.0, "silence starts on frame 24");
    assert_eq!(mixed.sample(at(47), 0), 0.0, "silence runs to frame 47");
    assert_eq!(mixed.sample(at(48), 0), 0.25, "the tail starts on frame 48");
    assert_eq!(mixed.sample(at(71), 0), 0.25, "the tail runs to frame 71");
}

#[test]
fn a_silent_bed_on_its_own_is_still_a_stream_of_zeros() {
    // The degenerate case: a whole film with no audible content must still
    // produce a full-length stream, because the picture is what has length.
    let timeline = Frame(48);
    let beds = vec![Bed::silent("only", Frame(0), at(48), format_of(2))];
    let (mixed, report) = mix(&beds, timeline, FPS, format_of(2)).expect("a mix");

    assert_eq!(
        mixed.frames(),
        96_000,
        "48 frames at 24 fps, 48 kHz, stereo"
    );
    assert!(mixed.is_digital_silence());
    assert!(report.peak == 0.0, "a silent mix peaks at zero, not at NaN");
}

// -------------------------------------------------------------- refusals

#[test]
fn the_silence_decision_is_over_the_whole_mix_and_not_over_each_bed() {
    // Ported from the filtergraph renderer's
    // `one_silent_clip_among_loud_ones_still_gets_normalised` and
    // `a_bed_alone_is_enough_to_make_the_film_not_silent`, which are the two
    // directions of one decision: *is this film silent?*
    //
    // The old renderer made that decision per picture segment, so a film carrying
    // one silent insert was judged silent and skipped `loudnorm` entirely — while
    // the report still claimed the target. And the converse: a silent slideshow
    // with a narration over it is silent and loud at the same time, and asking
    // only about the picture segments leaves a narrated film unnormalised.
    //
    // `a_silent_bed_on_its_own_is_still_a_stream_of_zeros` above pins the all-
    // silent direction. This pins the two mixed ones, which are the ones a
    // per-bed decision gets wrong.
    //
    // `loudnorm` on digital silence divides by a zero measurement, emits NaN, and
    // the encoder then aborts with a message naming the encoder rather than the
    // filter — so "is it silent" is a decision with teeth on both sides.
    use film_exec::audio::normalise;

    // A silent stretch in the middle of a film that is otherwise audible.
    //
    // The silent bed is placed where *nothing else* sounds, which is the whole
    // point: `mix` sums, so a silent bed on top of a loud one leaves no silence
    // in the output and would prove nothing. Here frames 12..24 are genuinely
    // zero and frames 0..12 and 24..36 are not.
    let beds = vec![
        bed_of_frames("head", 0, 12, 0.5),
        Bed::silent("silent-insert", Frame(12), at(12), format_of(1)),
        bed_of_frames("tail", 24, 12, 0.5),
    ];
    let (mut mixed, report) = mix(&beds, Frame(36), FPS, format_of(1)).expect("a mix");
    assert_eq!(report.beds, 3, "every bed is in the mix");
    assert!(
        !mixed.is_digital_silence(),
        "one silent insert does not make the film silent"
    );
    // The fixture has to be the shape it claims to be, or the assertion below is
    // passing for the wrong reason: there really is a silent stretch, and it is
    // bounded by sound on both sides.
    let silent_run = (0..mixed.frames())
        .filter(|n| mixed.sample(*n, 0) == 0.0)
        .count();
    assert_eq!(
        silent_run,
        at(12),
        "12 frames of real silence between two audible stretches"
    );
    assert!(mixed.sample(0, 0) > 0.0, "before the insert there is sound");
    assert!(
        mixed.sample(mixed.frames() - 1, 0) > 0.0,
        "and after it too"
    );
    let normalisation = normalise(&mut mixed, -14.0).expect("a legal target");
    assert!(
        normalisation.applied,
        "a film with a silent stretch in it still needs its loudness target"
    );

    // And the converse: a bed on its own is enough to make the film not silent,
    // even though the picture behind it carries nothing.
    let lone = vec![bed_of_frames("narration", 0, 24, 0.5)];
    let (mut narration, _) = mix(&lone, Frame(24), FPS, format_of(1)).expect("a mix");
    assert!(!narration.is_digital_silence());
    assert!(
        normalise(&mut narration, -14.0)
            .expect("a legal target")
            .applied,
        "a narrated slideshow is not a silent film"
    );

    // The boundary the decision actually turns on, so the two halves above are
    // not both passing for the same reason: silence throughout is silence, and
    // one non-zero sample anywhere is not.
    let all_silent = vec![
        Bed::silent("a", Frame(0), at(12), format_of(1)),
        Bed::silent("b", Frame(12), at(12), format_of(1)),
    ];
    let (mut silent, _) = mix(&all_silent, Frame(24), FPS, format_of(1)).expect("a mix");
    assert!(silent.is_digital_silence());
    let bypassed = normalise(&mut silent, -14.0).expect("a legal target");
    assert!(!bypassed.applied, "silence must bypass normalisation");
    assert_eq!(bypassed.measured_lufs, None, "and report no measurement");
    assert!(
        silent.data().iter().all(|v| v.is_finite()),
        "no NaN anywhere: normalising silence is the defect"
    );
}

#[test]
fn a_bed_that_overruns_the_timeline_is_refused() {
    // The ledger decides every clip's length, so this cannot happen for a plan
    // from `Plan::compile`. It is still refused rather than truncated: a silent
    // truncation yields a mix that is correct, silent, and out of sync.
    let beds = vec![bed_of_frames("long", 40, 100, 0.5)];
    let error = expect_error(mix(&beds, Frame(50), FPS, format_of(1)));
    assert!(
        matches!(error, ExecError::AudioBedPastEnd { .. }),
        "expected AudioBedPastEnd, got {error:?}"
    );
    // 40 frames of placement plus 100 frames of bed is frame 140.
    assert!(
        error.to_string().contains("runs to timeline frame 140"),
        "the message should name the overrun: {error}"
    );
}

#[test]
fn a_bed_in_another_format_is_refused_rather_than_resampled() {
    let beds = vec![Bed::silent("stereo-bed", Frame(0), at(100), format_of(2))];
    // The bed is stereo at 48 kHz; the film is mono at 44.1 kHz.
    let error = expect_error(mix(&beds, Frame(100), FPS, AudioFormat::new(44_100, 1)));
    assert!(
        matches!(error, ExecError::AudioFormatMismatch { .. }),
        "expected AudioFormatMismatch, got {error:?}"
    );
}

#[test]
fn an_empty_bed_list_still_produces_a_full_length_silent_mix() {
    let (mixed, report) = mix(&[], Frame(24), FPS, format_of(2)).expect("a mix");
    assert_eq!(mixed.frames(), 48_000);
    assert_eq!(report.beds, 0);
    assert!(mixed.is_digital_silence());
}

// ------------------------------------------------- the frame/sample clock

#[test]
fn frames_to_samples_is_exact_integer_arithmetic() {
    // Paper, no floating point anywhere: 24 fps is 2000 samples per frame at 48 kHz.
    assert_eq!(samples_for_frames(0, FPS, RATE), 0);
    assert_eq!(samples_for_frames(1, FPS, RATE), 2_000);
    assert_eq!(samples_for_frames(24, FPS, RATE), 48_000);
    assert_eq!(samples_for_frames(1, Fps { num: 30, den: 1 }, RATE), 1_600);

    // 24000/1001 fps, NTSC. One frame is 2002 samples exactly at 48 kHz, which a
    // `f64` conversion would land on 2001 or 2002 depending on the direction of
    // the rounding.
    let ntsc = Fps {
        num: 24_000,
        den: 1_001,
    };
    assert_eq!(samples_for_frames(1, ntsc, RATE), 2_002);

    // A negative span is zero, not a backwards stream.
    assert_eq!(samples_for_frames(-1, FPS, RATE), 0);
}

#[test]
fn the_frame_to_sample_rounding_is_half_away_from_zero() {
    // `frames * rate * den / num`, on integers. Half-frame cases must round up,
    // because truncation biases every bed half a sample early and those biases
    // do not cancel across a film.
    //
    // 1 frame at 2 fps and 1 Hz is 1 * 1 / 2 = 0.5 samples.
    assert_eq!(samples_for_frames(1, Fps { num: 2, den: 1 }, 1), 1);
    // 1 frame at 2 fps and 3 Hz is 1 * 3 / 2 = 1.5 -> 2.
    assert_eq!(samples_for_frames(1, Fps { num: 2, den: 1 }, 3), 2);
    // 1 frame at 2 fps and 2 Hz is exactly 1.0 -> 1, not 2.
    assert_eq!(samples_for_frames(1, Fps { num: 2, den: 1 }, 2), 1);
    // Just under a half: 1 * 5 / 4 = 1.25 -> 1.
    assert_eq!(samples_for_frames(1, Fps { num: 4, den: 1 }, 5), 1);
}

#[test]
fn the_two_directions_of_the_clock_agree() {
    // The inverse is only useful if it really is one, and a round trip through
    // two roundings is allowed to be off by one frame. Assert the bound, not
    // an exact identity, because that is the true property.
    for frames in [1i64, 2, 7, 24, 48, 219, 1000] {
        let samples = samples_for_frames(frames, FPS, RATE);
        let back = frames_for_samples(samples, FPS, RATE);
        assert!(
            (back - frames).abs() <= 1,
            "{frames} frames -> {samples} samples -> {back} frames"
        );
    }
}
