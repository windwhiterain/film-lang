//! Time-varying gain: a curve, applied per sample.
//!
//! The thing these tests are really about is that the gain curve is evaluated
//! **on the frame grid the keys are authored on**, and applied **per sample**.
//! Both halves are load-bearing and it is easy to write an implementation that
//! gets one of them wrong in a way that still sounds plausible, so the contract
//! is asserted sample by sample against `film_ir::Curve::evaluate` rather than
//! spot-checked.
//!
//! The IR surface this wants — an animated sibling of `Filter::Volume` — is
//! documented in `audio/automation.rs`; these tests build the curve directly, so
//! they do not depend on that change landing first.

mod support;

use film_exec::audio::{
    AudioFormat, GainCurve, Samples,
    automation::{decibels_to_linear, linear_to_decibels},
    frame_of_sample, frames_for_samples,
};
use film_ir::{Curve, Fps, Frame, Interp, KeyValue, Timebase};

const RATE: u32 = 48_000;
const FPS: Fps = Fps { num: 24, den: 1 };
/// One 24 fps frame at 48 kHz. Every sample-count expectation in this file goes
/// through this rather than through a literal, because 2000 is the number that
/// makes "per sample" and "per frame" visibly different things.
const SAMPLES_PER_FRAME: usize = 2_000;

fn format_of(channels: usize) -> AudioFormat {
    AudioFormat::new(RATE, channels)
}

fn key(at: i64, value: f64) -> KeyValue {
    KeyValue {
        at: Frame(at),
        value,
    }
}

fn curve(keys: Vec<KeyValue>) -> Curve {
    Curve::new(Timebase::Timeline, Interp::Linear, keys)
}

/// A block of ones, so a sample's value *is* its gain and the comparison reads
/// directly. A ramp or a sine would hide a gain error inside the signal.
fn ones(frames: usize) -> Samples {
    Samples::from_interleaved(vec![1.0; frames * SAMPLES_PER_FRAME], format_of(1))
}

// ------------------------------------------------- the curve is the authority

#[test]
fn every_sample_gets_exactly_the_curves_value_at_its_own_frame() {
    // The contract, asserted for all 8000 samples rather than a few: the
    // multiplication happens per sample, and the value multiplied in is
    // `10^(decibels / 20)` where the decibels are `Curve::evaluate` at the frame
    // that sample falls in. Nothing here is re-derived — the expectation is the
    // IR's own evaluator, so a change to curve semantics cannot leave this test
    // agreeing with a stale idea of them.
    let keys = vec![key(0, 0.0), key(1, 6.0), key(2, -12.0), key(3, -6.0)];
    let authoritative = curve(keys.clone());

    let input = ones(4);
    let mut out = input.clone();
    GainCurve::from_decibels(authoritative.clone())
        .apply(&mut out, Frame(0), FPS)
        .expect("a finite curve");

    for n in 0..out.frames() {
        let frame = Frame(frame_of_sample(n as i64, FPS, RATE));
        let want = decibels_to_linear(authoritative.evaluate(frame));
        assert!(
            (out.sample(n, 0) - want).abs() < 1e-12,
            "sample {n} (frame {}) is {} but the curve says {want}",
            frame.0,
            out.sample(n, 0)
        );
    }
}

#[test]
fn a_sample_belongs_to_the_frame_it_starts_in() {
    // The rounding that the gain path needs and the length path must not have.
    // Sample 1000 at 24 fps / 48 kHz is 20.8 ms into frame 0, and it belongs to
    // frame 0. `frames_for_samples` would round it into frame 1, which would
    // start every fade 20.8 ms early on every clip — a small, constant,
    // entirely invisible-in-a-test error.
    assert_eq!(frame_of_sample(0, FPS, RATE), 0);
    assert_eq!(frame_of_sample(999, FPS, RATE), 0);
    assert_eq!(
        frame_of_sample(1_000, FPS, RATE),
        0,
        "half a frame in is still frame 0"
    );
    assert_eq!(
        frame_of_sample(1_999, FPS, RATE),
        0,
        "the last sample of frame 0"
    );
    assert_eq!(
        frame_of_sample(2_000, FPS, RATE),
        1,
        "the first sample of frame 1"
    );
    assert_eq!(
        frame_of_sample(SAMPLES_PER_FRAME as i64 * 4 - 1, FPS, RATE),
        3
    );

    // The contrast that makes the two functions distinct. 1000 samples is
    // 0.5 frames as a *length*, which rounds up; it is frame 0 as a
    // *containment*, which floors.
    assert_eq!(frame_of_sample(1_000, FPS, RATE), 0);
    assert_eq!(frames_for_samples(1_000, FPS, RATE), 1);
}

#[test]
fn the_gain_holds_across_the_samples_inside_one_frame() {
    // The honest statement of the current behaviour, and the reason it is
    // documented rather than assumed: the *value* is constant across the 2000
    // samples of a frame, because the keys are placed in frames. What is per
    // sample is the multiplication. A test that claimed finer resolution than
    // the IR can express would be a test of a private evaluator that does not
    // exist.
    let mut gain = GainCurve::from_decibels(curve(vec![key(0, 0.0), key(1, -6.0)]));
    assert!((gain.at(Frame(0)) - 1.0).abs() < 1e-12, "frame 0 is unity");
    assert!(
        (gain.at(Frame(1)) - 10.0_f64.powf(-6.0 / 20.0)).abs() < 1e-12,
        "frame 1 is -6 dB"
    );
}

#[test]
fn a_curve_read_between_its_keys_matches_curve_evaluate() {
    // A duck over four frames from unity to -12 dB, in decibels. At frame 2 the
    // linear gain is 10^(-6/20) = 0.501187..., which is the arithmetic mean of
    // the two *decibel* endpoints and **not** the arithmetic mean of the two
    // linear ones (0.6256, or 0.7943 if you average the endpoint multipliers
    // before applying them). Interpolating in the right domain is the point, and
    // getting it wrong produces a duck that spends most of its travel near the
    // quiet end.
    let keys = vec![key(0, 0.0), key(4, -12.0)];
    let c = curve(keys);
    let mut gain = GainCurve::from_decibels(c.clone());

    for f in 0..=4i64 {
        let want = decibels_to_linear(c.evaluate(Frame(f)));
        assert!(
            (gain.at(Frame(f)) - want).abs() < 1e-12,
            "frame {f}: got {} want {want}",
            gain.at(Frame(f))
        );
    }
    assert!(
        (gain.at(Frame(2)) - 0.501_187_233_627_272).abs() < 1e-9,
        "the halfway gain is the halfway *decibel*: 10^(-6/20) = 0.501187"
    );
    // The wrong domain, computed rather than quoted, so the comparison is between
    // two numbers this test produced. Interpolating the *converted* multipliers
    // gives 0.6256, and the implementation deliberately does not give that.
    let linear_interpolation = 1.0 + (decibels_to_linear(-12.0) - 1.0) * 0.5;
    assert!(
        (linear_interpolation - 0.625_594_321_575_479).abs() < 1e-9,
        "0.6256 is what converting the keys first would have produced"
    );
    assert!(
        (linear_interpolation - gain.at(Frame(2))).abs() > 0.1,
        "the two domains must be audibly different, or the choice does not matter"
    );
}

#[test]
fn a_duck_actually_ducks_the_bed_it_is_applied_to() {
    // The use this module exists for: a music bed under a narration. Unity, then
    // -12 dB across the middle, then back to unity.
    let c = curve(vec![key(0, 0.0), key(2, -12.0), key(4, 0.0)]);
    let authoritative = c.clone();

    let input = ones(4);
    let mut out = input.clone();
    let mut gain = GainCurve::from_decibels(c);
    gain.apply(&mut out, Frame(0), FPS).expect("a finite curve");

    // Frame 0: unity. Frame 2: -12 dB. Frame 4 would be unity again but the
    // block is only four frames.
    assert!(
        (out.sample(0, 0) - 1.0).abs() < 1e-12,
        "frame 0 is not ducked"
    );
    let middle = out.sample(SAMPLES_PER_FRAME * 2, 0);
    assert!(
        (middle - decibels_to_linear(authoritative.evaluate(Frame(2)))).abs() < 1e-12,
        "frame 2 should be 10^(-12/20) = 0.251189, got {middle}"
    );
    assert!(
        (middle - 0.251_188_643_150_958).abs() < 1e-9,
        "10^(-12/20) = 0.251189"
    );
}

#[test]
fn the_curve_is_read_at_the_frames_the_bed_is_placed_on() {
    // A duck is authored on the programme's clock (the IR's default
    // `Timebase::Timeline`), so a bed placed at frame 600 must see the curve
    // around 600 — not around 0. Reading at zero would duck the wrong part of
    // the music, which is inaudible in a unit test and very audible in a film.
    //
    // Both directions are asserted, because a bug that read at zero and a bug
    // that read at 600 are equally wrong if only one is checked.
    let c = curve(vec![
        key(0, 0.0),
        key(600, 0.0),
        key(602, -12.0),
        key(604, 0.0),
    ]);
    let authoritative = c.clone();

    // Placed at 600: ducked, per the keys.
    let input = ones(4);
    let mut on_place = input.clone();
    GainCurve::from_decibels(c.clone())
        .apply(&mut on_place, Frame(600), FPS)
        .expect("a finite curve");
    for n in 0..on_place.frames() {
        let local = Frame(frame_of_sample(n as i64, FPS, RATE));
        let want = decibels_to_linear(authoritative.evaluate(Frame(600 + local.0)));
        assert!(
            (on_place.sample(n, 0) - want).abs() < 1e-12,
            "sample {n} at local frame {}: got {} want {want}",
            local.0,
            on_place.sample(n, 0)
        );
    }
    assert!(
        (on_place.sample(SAMPLES_PER_FRAME * 2, 0) - decibels_to_linear(-12.0)).abs() < 1e-12,
        "frame 602 of the programme is where the duck bottoms out"
    );

    // Placed at 0: entirely before the duck, so the curve clamps to its first key
    // and nothing is attenuated. Reading at 600 instead would have ducked it.
    let mut at_zero = input.clone();
    GainCurve::from_decibels(c)
        .apply(&mut at_zero, Frame(0), FPS)
        .expect("a finite curve");
    assert!(
        at_zero.data().iter().all(|v| (*v - 1.0).abs() < 1e-12),
        "a bed at frame 0 is before the duck and must be untouched"
    );
}

// ------------------------------------------------------------- the fold

#[test]
fn a_constant_decibel_curve_folds_to_a_linear_gain_not_to_its_decibel_number() {
    // A real bug this shape invites. `Property::from_curve` folds a constant
    // curve to its first key's value *verbatim*, so a fold that ran on *linear*
    // keys would hand back a gain of **-6.0** — an inversion that scales by six,
    // rather than an attenuation of 6 dB. `GainCurve` holds the curve in decibels
    // and converts on read, so the fold sees `-6.0` dB and `at` answers
    // `10^(-6/20)`.
    let c = curve(vec![key(0, -6.0), key(10, -6.0)]);
    let mut gain = GainCurve::from_decibels(c);

    assert!(
        gain.is_constant(),
        "a stepped curve holding one value is constant"
    );
    let value = gain.at(Frame(5));
    assert!(
        (value - 0.501_187_233_627_272).abs() < 1e-9,
        "expected 10^(-6/20) = 0.501187, got {value}"
    );
    assert!(value > 0.0, "a gain must not be negative");
    assert!(
        (gain.decibels_at(Frame(5)) - -6.0).abs() < 1e-9,
        "and it reads back as -6.0 dB"
    );
}

#[test]
fn a_linear_gain_and_a_decibel_gain_name_the_same_number() {
    // The two spellings of a constant must not be able to disagree, because a
    // caller has both and they are 3 dB apart if the conversion is wrong.
    let mut linear = GainCurve::linear(0.5).expect("a non-negative gain is legal");
    let mut decibels = GainCurve::decibels(linear_to_decibels(0.5));
    assert_eq!(linear.at(Frame(0)), decibels.at(Frame(0)));
    assert_eq!(linear.at(Frame(0)), 0.5);
    assert!((decibels.decibels_at(Frame(0)) - -6.020_599_913_279_624).abs() < 1e-9);
}

#[test]
fn a_negative_or_non_finite_linear_gain_is_refused() {
    // Phase inversion has to be asked for in decibels, where it is visible.
    for bad in [-0.5, -1.0, f64::INFINITY, f64::NAN] {
        let error = support::expect_error(GainCurve::linear(bad));
        assert!(
            matches!(error, film_exec::ExecError::BadAudioGain { .. }),
            "expected BadAudioGain for {bad}, got {error:?}"
        );
    }
    // A gain of exactly zero is legal and is a full mute, not an error.
    let mut mute = GainCurve::linear(0.0).expect("zero is a gain");
    assert_eq!(mute.at(Frame(0)), 0.0);
}

#[test]
fn unity_gain_leaves_every_sample_untouched() {
    // The no-filter case. A clip with no `Volume` must come out of the audio path
    // bit-identical, or every unfiltered clip in every film picks up an
    // attenuation it never asked for.
    let input = {
        let mut s = ones(2);
        for (n, v) in s.data_mut().iter_mut().enumerate() {
            *v = (n as f64 * 0.001).sin() * 0.9;
        }
        s
    };
    let mut out = input.clone();
    let mut gain = GainCurve::unity();
    assert!(gain.is_constant());
    gain.apply(&mut out, Frame(0), FPS)
        .expect("unity is finite");
    assert_eq!(out, input, "unity gain must be the identity");
}

#[test]
fn the_default_gain_is_unity() {
    let mut gain = GainCurve::default();
    assert!((gain.at(Frame(0)) - 1.0).abs() < 1e-12);
    assert!(gain.is_constant());
}

#[test]
fn a_constant_decibel_gain_matches_its_folded_value_everywhere() {
    let mut constant = GainCurve::decibels(-9.0);
    let mut folded = GainCurve::from_decibels(curve(vec![key(0, -9.0), key(4, -9.0)]));
    for f in [-10i64, 0, 1, 2, 4, 99] {
        assert_eq!(constant.at(Frame(f)), folded.at(Frame(f)));
    }
}

// ------------------------------------------------------------ the cursor

#[test]
fn a_forward_sweep_never_rewinds() {
    // SPEC §6's O(1) amortised claim is only true if the walk moves forwards, so
    // it is counted rather than promised. A per-sample sweep across a bed is the
    // case that has to stay at zero: at 48000 samples per second a rewind per
    // frame would be a rewind per 2000 samples and nobody would see it.
    let mut gain = GainCurve::from_decibels(curve(vec![key(0, 0.0), key(3, 1.0), key(9, 0.5)]));
    let mut samples = ones(10);
    gain.apply(&mut samples, Frame(0), FPS)
        .expect("a finite curve");
    assert_eq!(
        gain.rewinds(),
        0,
        "a forward sweep must not rewind the interval cursor"
    );
}

#[test]
fn a_backwards_sweep_rewinds_rather_than_answering_stale() {
    // The counterpart, and the reason the counter is worth having: a cursor that
    // answered a backwards query from its current interval would return a
    // plausible number for the wrong frame.
    let mut gain = GainCurve::from_decibels(curve(vec![key(0, 0.0), key(10, -10.0)]));
    let forward = gain.at(Frame(9));
    let rewinds_before = gain.rewinds();
    let backward = gain.at(Frame(1));

    assert_eq!(
        gain.rewinds(),
        rewinds_before + 1,
        "a query before the last one must count a rewind"
    );
    // The curve ramps 0 to -10 dB, so frame 1 is -1 dB and frame 9 is -9 dB.
    assert!(
        (backward - decibels_to_linear(-1.0)).abs() < 1e-12,
        "frame 1 of a 0..-10 dB ramp is 10^(-0.05), got {backward}"
    );
    assert!((forward - decibels_to_linear(-9.0)).abs() < 1e-12);
}

#[test]
fn a_spline_gain_is_evaluated_rather_than_folded() {
    // `Property` refuses to fold a `b_spline`, because a uniform cubic over
    // equal control values returns `v * sum(basis)` and that sum is one only
    // mathematically — folding it would differ from `Curve::evaluate` in the low
    // bits. So a spline stays animated and is evaluated every time.
    let c = Curve::new(
        Timebase::Timeline,
        Interp::BSpline,
        vec![key(0, 0.2), key(10, 0.4), key(20, 0.2), key(30, 0.4)],
    );
    let authoritative = c.clone();
    let mut gain = GainCurve::from_decibels(c);
    assert!(!gain.is_constant(), "a spline is not foldable");
    for f in 0..=30i64 {
        let want = decibels_to_linear(authoritative.evaluate(Frame(f)));
        assert!((gain.at(Frame(f)) - want).abs() < 1e-12, "frame {f}");
    }
}

// ------------------------------------------------------------- the edges

#[test]
fn a_deep_duck_silences_without_producing_nan() {
    // The case that made `loudnorm`'s NaN possible, at the amplitude that
    // matters. A bed carrying samples of a million, attenuated by 200 dB, must
    // come out as finite near-silence — not as `0 * inf`.
    let loud: Vec<f64> = (0..100)
        .map(|n| if n % 2 == 0 { 1.0e6 } else { -1.0e6 })
        .collect();
    let input = Samples::from_interleaved(loud, format_of(1));
    let mut out = input.clone();
    GainCurve::from_decibels(curve(vec![key(0, -200.0), key(1, -200.0)]))
        .apply(&mut out, Frame(0), FPS)
        .expect("-200 dB is finite, just very quiet");
    assert!(out.data().iter().all(|v| v.is_finite()));
    assert!(
        out.data().iter().all(|v| v.abs() < 1e-3),
        "200 dB down from 1e6 is about 1e-4, not silence and not a NaN"
    );
}

#[test]
fn an_exact_mute_is_zeros_and_stays_that_length() {
    // A gain of exactly zero is the only mute that is exact, and it is
    // reachable: `GainCurve::linear(0.0)` is the legal spelling, and it makes the
    // round trip through `-inf` dB. Silence is a value here, not an absent
    // stream — the block keeps its length so the picture stays in sync.
    let loud: Vec<f64> = (0..SAMPLES_PER_FRAME)
        .map(|n| if n % 2 == 0 { 1.0e6 } else { -1.0e6 })
        .collect();
    let input = Samples::from_interleaved(loud, format_of(1));
    let before = input.frames();
    let mut out = input.clone();

    let mut mute = GainCurve::linear(0.0).expect("zero is a gain");
    assert!(
        mute.decibels_at(Frame(0)).is_infinite(),
        "0.0 gain is -inf dB"
    );
    mute.apply(&mut out, Frame(0), FPS).expect("zero is finite");

    assert!(
        out.data().iter().all(|v| *v == 0.0),
        "a full mute is exact zeros"
    );
    assert!(out.data().iter().all(|v| v.is_finite()));
    assert_eq!(out.frames(), before, "and it holds its length");
    assert!(out.is_digital_silence());
}

#[test]
fn a_non_finite_gain_is_refused_rather_than_poisoning_every_sample() {
    // `0.0 * inf` is NaN, and an encoder handed NaN refuses the stream with
    // "Input contains (near) NaN". The refusal happens here, where it can name
    // the frame, instead of in a subprocess three stages later.
    let mut samples = ones(4);
    // `discrete`, so the curve holds 0.0 through frames 0 and 1 and only becomes
    // infinite from frame 2. A linear ramp would be infinite at frame 1 already,
    // which would make the frame named in the error a detail of the
    // interpolation rather than of the refusal.
    let infinite = Curve::new(
        Timebase::Timeline,
        Interp::Discrete,
        vec![key(0, 0.0), key(1, 0.0), key(2, f64::INFINITY)],
    );
    let error = support::expect_error(GainCurve::from_decibels(infinite).apply(
        &mut samples,
        Frame(0),
        FPS,
    ));
    match error {
        film_exec::ExecError::NonFiniteAudioGain { at, gain } => {
            assert_eq!(at, Frame(2), "the refusal names the frame");
            assert!(gain.is_infinite());
        }
        other => panic!("expected NonFiniteAudioGain, got {other:?}"),
    }
    // `linear_to_decibels` is where an infinity would come from in practice.
    assert!(linear_to_decibels(0.0).is_infinite());
    assert!(linear_to_decibels(-1.0).is_infinite());
    assert!((linear_to_decibels(1.0) - 0.0).abs() < 1e-12);
    assert!((decibels_to_linear(-6.0) - 0.501_187_233_627_272).abs() < 1e-9);
}

#[test]
fn the_gain_curve_survives_for_a_plan_report() {
    // A `GainCurve` that is not readable cannot be audited, and an undeclared
    // gain is exactly the kind of thing `--plan-only` exists to surface.
    let gain = GainCurve::from_decibels(curve(vec![key(0, 0.0), key(4, -12.0)]));
    assert!(gain.curve().is_some(), "an animated gain keeps its curve");
    let keys = gain.curve().expect("animated").keys.clone();
    assert_eq!(keys.len(), 2);
    // The stored keys are in **decibels** — the unit `Filter::Volume { gain_db }`
    // already uses — so a report reads back exactly what the IR wrote, with no
    // conversion table next to it.
    assert_eq!(keys[0].value, 0.0);
    assert_eq!(keys[1].value, -12.0);
}
