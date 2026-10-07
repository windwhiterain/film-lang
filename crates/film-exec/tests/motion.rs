//! Curves, their clocks, and grading — against `Curve::evaluate` and against
//! closed-form values.
//!
//! `film_ir::Curve::evaluate` is the semantic authority for an animated property
//! and this phase does not change it, so it is the oracle here: every frame a
//! property is asked about is compared against it, including the frames where a
//! cursor is most likely to be wrong — the keys themselves, one before the first,
//! one after the last, and a rewind.
//!
//! The grading half has no oracle at all. Every expected value is worked out from
//! a published formula on paper: the CIE daylight locus for temperature, the
//! sRGB transfer function for what a working space means, and the definition of a
//! stop for exposure.

mod support;

use film_exec::geom::{Placed, Point, TransformTrack};
use film_exec::grade::{self, kelvin_gains, Grade, Setting};
use film_exec::plan::Plan;
use film_exec::property::Property;
use film_exec::Scale;
use film_ir::{Curve, Film, Filter, Frame, Interp, KeyValue, Motion, Timebase, TrackKind};
use support::{clip, film_one_asset, fps, track};

fn k(at: i64, value: f64) -> KeyValue {
    KeyValue {
        at: Frame(at),
        value,
    }
}

fn curve(interp: Interp, keys: Vec<KeyValue>) -> Curve {
    Curve::new(Timebase::Timeline, interp, keys)
}

/// A picture whose every pixel is uniquely identifiable, in exact `f32` values.
fn ramp(width: u32, height: u32) -> Vec<f32> {
    let mut out = Vec::new();
    for y in 0..height {
        for x in 0..width {
            out.push(x as f32 / 8.0);
            out.push(y as f32 / height as f32);
            out.push(0.5);
        }
    }
    out
}

fn red(picture: &[f32], width: u32, x: u32, y: u32) -> f32 {
    picture[((y as usize * width as usize) + x as usize) * 3]
}

// ===========================================================================
// Curves
// ===========================================================================

/// Every interpolation, at every key, between keys, and past both ends.
#[test]
fn a_property_agrees_with_evaluate_at_every_frame() {
    for (interp, keys) in [
        (
            Interp::Linear,
            vec![k(0, 0.0), k(5, 10.0), k(9, -3.5), k(20, 100.0)],
        ),
        (
            Interp::Discrete,
            vec![k(0, 1.0), k(1, 2.0), k(3, 4.0), k(12, 8.0), k(13, 16.0)],
        ),
        (
            Interp::BSpline,
            vec![
                k(0, 0.0),
                k(12, 120.0),
                k(24, 40.0),
                k(36, 170.0),
                k(47, 100.0),
            ],
        ),
    ] {
        let source = curve(interp, keys);
        let mut property = Property::from_curve(source.clone());
        for f in -5..=25i64 {
            let got = property.at(Frame(f));
            let want = source.evaluate(Frame(f));
            assert!(
                got.to_bits() == want.to_bits() || got == want,
                "{interp:?} at frame {f}: {got} is not evaluate's {want}"
            );
        }
    }
}

/// **Outside the key range a curve holds, it does not extrapolate.** With its own
/// values, so an implementation that extrapolated cannot pass.
#[test]
fn outside_the_key_range_a_curve_holds_its_end_value() {
    let linear = curve(Interp::Linear, vec![k(10, 5.0), k(20, 15.0)]);
    let mut property = Property::from_curve(linear);
    for f in [-1000i64, 9, 10] {
        assert_eq!(
            property.at(Frame(f)),
            5.0,
            "the first key holds to the left"
        );
    }
    for f in [20, 21, 1000] {
        assert_eq!(property.at(Frame(f)), 15.0, "and the last to the right");
    }
    // The midpoint, so the "holds" above is not passing because nothing moves.
    assert_eq!(property.at(Frame(15)), 10.0);
}

/// A linear curve at the exact midpoint is the average of its keys, and a discrete
/// one is the lower key. Both are hand arithmetic, and they are the two frames an
/// off-by-one interval gets wrong.
#[test]
fn the_frames_where_an_interval_walk_goes_wrong() {
    let mut linear = Property::from_curve(curve(Interp::Linear, vec![k(0, 0.0), k(10, 100.0)]));
    for (f, want) in [(0, 0.0), (1, 10.0), (5, 50.0), (9, 90.0), (10, 100.0)] {
        assert_eq!(linear.at(Frame(f)), want, "linear at {f}");
    }
    // Discrete keys need not be evenly spaced; that is the point of the mode.
    let mut discrete = Property::from_curve(curve(
        Interp::Discrete,
        vec![k(0, 1.0), k(1, 2.0), k(7, 9.0), k(8, 100.0)],
    ));
    for (f, want) in [(0, 1.0), (1, 2.0), (2, 2.0), (6, 2.0), (7, 9.0), (8, 100.0)] {
        assert_eq!(discrete.at(Frame(f)), want, "discrete at {f}");
    }
}

/// A rewind makes the answer right again, and it is counted so that "frames only
/// advance" is an observation rather than a promise.
#[test]
fn a_rewind_makes_a_backwards_frame_correct_again() {
    let source = curve(Interp::Linear, vec![k(0, 0.0), k(10, 100.0), k(20, 0.0)]);
    let mut property = Property::from_curve(source.clone());

    assert_eq!(property.at(Frame(15)), 50.0, "the second interval");
    assert_eq!(property.rewinds(), 0, "a forward sweep never rewinds");
    for f in 16..=20 {
        property.at(Frame(f));
    }
    assert_eq!(property.rewinds(), 0);

    assert_eq!(property.at(Frame(2)), 20.0, "back in the first interval");
    assert_eq!(
        property.rewinds(),
        1,
        "and the cursor said so rather than answering from a stale interval"
    );
    // Every earlier frame is right again, not just this one.
    for f in -3..=20i64 {
        assert_eq!(
            property.at(Frame(f)),
            source.evaluate(Frame(f)),
            "frame {f}"
        );
    }
}

/// A curve whose keys all carry the same value is a constant, and is resolved once.
///
/// The rule is the *values*, not the key count or the mode — the same rule
/// `SpeedSpec` applies to a rate, and for the same reason: a caller has to be able
/// to tell from a plan that a property cannot move.
#[test]
fn a_constant_curve_is_resolved_once_and_is_not_animated() {
    for interp in [Interp::Linear, Interp::Discrete] {
        let property = Property::from_curve(curve(interp, vec![k(0, 3.0), k(24, 3.0)]));
        assert!(property.is_constant(), "{interp:?} over equal values folds");
        assert!(!property.is_animated());
        assert_eq!(property.constant_value(), Some(3.0));
        assert!(
            property.curve().is_none(),
            "and the curve is gone from the plan"
        );
    }
    // A one-key curve is a constant under every mode, including a spline:
    // `Curve::evaluate` answers it from that key before the mode is consulted.
    let single = Property::from_curve(curve(Interp::BSpline, vec![k(7, 42.0)]));
    assert!(single.is_constant());
    assert_eq!(single.constant_value(), Some(42.0));
}

/// **A B-spline over equal values does not fold**, and this is the one place the
/// rule above is not applied.
///
/// A uniform cubic B-spline over equal control values returns `v * sum(basis)`,
/// and that sum is one mathematically and not in `f64`. Folding would therefore
/// answer a slightly different number from `Curve::evaluate`, and "slightly" is
/// exactly the word a bit-exactness claim cannot contain. So a spline is always
/// evaluated, which is also the one place SPEC §6's `O(1)` does not hold.
#[test]
fn a_spline_over_equal_values_still_agrees_with_evaluate() {
    let source = curve(
        Interp::BSpline,
        vec![k(0, 3.0), k(8, 3.0), k(16, 3.0), k(24, 3.0)],
    );
    let property = Property::from_curve(source.clone());
    assert!(
        property.is_animated(),
        "a spline over equal values is still animated, because folding it would \
         not be exact"
    );
    let mut property = property;
    for f in -4..=28i64 {
        assert_eq!(
            property.at(Frame(f)),
            source.evaluate(Frame(f)),
            "spline at {f}"
        );
    }
}

// ===========================================================================
// The clock
// ===========================================================================

/// A key at frame 120 means the same instant wherever the clip is cut, so
/// timeline keys are shifted by where the clip sits.
#[test]
fn a_timeline_clock_is_localised_by_where_the_clip_sits() {
    let authored = curve(Interp::Linear, vec![k(100, 0.0), k(124, 40.0)]);
    let mut clip = clip("c1", "a", 0, 24, 100);
    clip.filters.push(Filter::Motion(Motion {
        x: Some(authored.clone()),
        ..Motion::default()
    }));
    let local = film_exec::geom::local(&authored, clip.src_in, clip.at);
    assert_eq!(
        local.keys,
        vec![k(0, 0.0), k(24, 40.0)],
        "100 and 124 on the programme are 0 and 24 on the clip"
    );
    // And the value at the clip's own first and last frames.
    let mut property = Property::from_curve(local);
    assert_eq!(property.at(Frame(0)), 0.0);
    assert_eq!(property.at(Frame(24)), 40.0);
    assert_eq!(property.at(Frame(12)), 20.0);
}

/// A source clock is shifted by the in-point instead, because a key there names a
/// *picture* rather than an instant.
///
/// The distinction is invisible on a clip at frame zero with `src_in` zero, which
/// is the case that would let a timebase be ignored: this clip sits at 100 and
/// starts at source frame 50, and the same keys authored on the *timeline* clock
/// would land 50 frames earlier. Both are asserted, so a timebase that is ignored
/// fails here rather than on a film that happens to start at the origin.
#[test]
fn a_source_clock_is_localised_by_the_in_point() {
    let authored = Curve::new(
        Timebase::SourceFrame,
        Interp::Linear,
        vec![k(50, 0.0), k(74, 40.0)],
    );
    let at = Frame(100);
    let src_in = Frame(50);
    let local = film_exec::geom::local(&authored, src_in, at);
    assert_eq!(local.keys, vec![k(0, 0.0), k(24, 40.0)]);
    assert_eq!(
        local.timebase,
        Timebase::Timeline,
        "and the rewritten curve says so, rather than leaving a source clock on \
         keys that are no longer in it"
    );

    // The same keys on the timeline clock are a different picture, 50 frames on.
    let on_the_timeline = Curve::new(
        Timebase::Timeline,
        Interp::Linear,
        vec![k(50, 0.0), k(74, 40.0)],
    );
    let other = film_exec::geom::local(&on_the_timeline, src_in, at);
    assert_eq!(
        other.keys,
        vec![k(-50, 0.0), k(-26, 40.0)],
        "which is why the timebase is not a detail"
    );
}

// ===========================================================================
// A clip's length
// ===========================================================================

/// **A clip's length does not depend on whether a property is constant.** The
/// property the old renderer could not offer.
///
/// In the old renderer a filter that appeared and disappeared mid-clip forced a
/// cut, so a monotone two-key zoom and a five-key zoom cost different numbers of
/// filter chains for the same 240 frames — and the cut *was* the shot. Here the
/// geometry is asked once per frame and the schedule knows about layers and
/// nothing else, so a clip with a five-key animation and a clip with no filters
/// declare the same length, the same total, and the same single span.
#[test]
fn a_clip_with_an_animation_declares_the_same_length_as_one_without() {
    let mut animated = clip("animated", "a", 0, 24, 0);
    animated.filters.push(Filter::Motion(Motion {
        x: Some(curve(
            Interp::Linear,
            vec![k(0, 0.0), k(6, 30.0), k(12, 0.0), k(18, 30.0), k(24, 0.0)],
        )),
        scale: Some(curve(
            Interp::BSpline,
            vec![k(0, 1.0), k(12, 1.2), k(24, 1.5)],
        )),
        rotate: Some(curve(
            Interp::Discrete,
            vec![k(0, 0.0), k(12, 5.0), k(24, 0.0)],
        )),
        ..Motion::default()
    }));
    animated.filters.push(Filter::ColorAdjust {
        brightness: Some(0.1),
        contrast: Some(1.2),
        saturation: Some(0.9),
        gamma: Some(1.1),
    });

    let plain = clip("plain", "a", 0, 24, 0);

    let rate = fps("24");
    let animated_film = film_one_asset(
        "animated",
        rate,
        64,
        64,
        "src.mkv",
        rate,
        vec![track("V1", TrackKind::Video, vec![animated])],
    );
    let plain_film = film_one_asset(
        "plain",
        rate,
        64,
        64,
        "src.mkv",
        rate,
        vec![track("V1", TrackKind::Video, vec![plain])],
    );

    let a = Plan::compile(&animated_film).expect("a plan");
    let b = Plan::compile(&plain_film).expect("a plan");

    assert_eq!(a.total, b.total, "the same total length");
    assert_eq!(a.total_frames(), Frame(24));
    assert_eq!(a.layers[0].len, b.layers[0].len, "the same clip length");
    assert_eq!(
        film_exec::Schedule::new(&a).spans().len(),
        film_exec::Schedule::new(&b).spans().len(),
        "and one span each: no geometry boundary is a cut"
    );
    assert_eq!(film_exec::Schedule::new(&a).spans().len(), 1);
    // The geometry is genuinely there, so the equality above is not because both
    // films asked for nothing.
    assert!(a.layers[0].geometry.is_animated());
    assert!(!b.layers[0].geometry.is_animated());
}

/// A constant property and an animated one that happens to hold the same value
/// produce the same transform, which is the same superset relation one level down.
#[test]
fn a_constant_property_and_a_flat_curve_are_the_same_transform() {
    let picture_size = (64u32, 64u32);
    let mut constant = TransformTrack::identity();
    constant.scale_x = Property::one();
    constant.scale_y = Property::one();
    let mut flat = TransformTrack::identity();
    flat.scale_x = Property::from_curve(curve(Interp::Linear, vec![k(0, 1.0), k(24, 1.0)]));
    flat.scale_y = Property::from_curve(curve(
        Interp::Discrete,
        vec![k(0, 1.0), k(12, 1.0), k(24, 1.0)],
    ));

    for frame in [0i64, 5, 12, 24] {
        assert_eq!(
            constant.at(Frame(frame), picture_size, Scale::FULL),
            flat.at(Frame(frame), picture_size, Scale::FULL),
            "frame {frame}: a flat curve is a constant"
        );
    }
}

/// A pan curve reaches the picture, at every frame, at the position the curve says.
#[test]
fn an_animated_pan_moves_the_picture_at_every_frame() {
    let picture = ramp(64, 8);
    let mut track = TransformTrack::identity();
    // A monotone 0 -> 32 pixel pan over 32 frames, which is exactly one pixel per
    // frame: an integer shift at every frame, so every frame is bit-exact and the
    // "did it move" question has a closed answer.
    track.pan_x = Property::from_curve(curve(Interp::Linear, vec![k(0, 0.0), k(32, 32.0)]));

    for frame in [0i64, 1, 7, 16, 31, 32] {
        let transform = track.at(Frame(frame), (64, 8), Scale::FULL);
        let mut placed = Placed::new((64, 8));
        transform.draw(&mut placed, &picture, (64, 8));
        let offset = frame as u32;
        for x in offset..64u32 {
            assert_eq!(
                red(&placed.rgb, 64, x, 4).to_bits(),
                red(&picture, 64, x - offset, 4).to_bits(),
                "frame {frame}, column {x}"
            );
            assert!(
                placed.covered[x as usize],
                "frame {frame}: column {x} is inside the picture"
            );
        }
        // The picture moved *right*, so the columns it left are on the left, and
        // a layer that has moved off its own canvas has to leave them alone rather
        // than holding an edge that is not there.
        for x in 0..offset {
            assert!(
                !placed.covered[x as usize],
                "frame {frame}: column {x} was vacated, not filled"
            );
        }
    }
}

// ===========================================================================
// Grading
// ===========================================================================

/// A neutral grade changes nothing, bit for bit.
///
/// Six parameters, each guarded on its own neutral value, and the reason is a
/// checksum: `0.5 + 1.0 * (v - 0.5)` is not `v` for every `f32`, and a document
/// that writes a contrast of `1.0` has to produce the same bytes as one that
/// writes no grade at all.
///
/// The value `0.1` is in the fixture for a measured reason and is the whole
/// reason this test is worth having: `0.1 - 0.5` rounds to `-0.4` and `0.5 +
/// -0.4` rounds to `0.099999994`, one unit in the last place away from `0.1`. So
/// the contrast's neutral guard is not tidiness — removing it is a mutation this
/// test catches on this value, where a fixture of powers of two would not.
#[test]
fn a_neutral_grade_changes_nothing_bit_for_bit() {
    let mut values: Vec<f32> = ramp(8, 2);
    // The measured witness, as a literal rather than read back from the code.
    assert_eq!(
        0.5f32 + 1.0f32 * (0.1f32 - 0.5f32),
        0.099_999_994,
        "the pivot form is not the identity on 0.1, which is why it is guarded"
    );
    for value in [0.1f32, 0.2, 0.05, 0.7, 0.0, 1.0, 0.25, 0.333] {
        values.push(value);
        values.push(value);
        values.push(value);
    }
    let before = values.clone();
    assert!(Setting::default().is_neutral());
    Setting::default().apply(&mut values);
    for (index, (got, want)) in values.iter().zip(before.iter()).enumerate() {
        assert_eq!(
            got.to_bits(),
            want.to_bits(),
            "sample {index}: {got} is not {want}"
        );
    }
    assert!(Grade::default().is_identity());
    let mut track = Grade::default();
    assert!(track.at(Frame(0)).is_neutral());
    assert!(track.at(Frame(99)).is_neutral());
}

/// **Exposure is a count of stops, and that only means something in linear light.**
///
/// A stop is a factor of two in *luminance*. Applying the same `+1 stop` to a
/// working value gives a luminance gain that depends on the space, and the
/// numbers below are `srgb_to_linear` worked out on paper:
///
/// | value | linear | gamma_srgb |
/// |---|---|---|
/// | 0.10 | x2.000 | x3.303 = 1.724 stops |
/// | 0.25 | x2.000 | x4.206 = 2.072 stops |
/// | 0.50 | x2.000 | x4.673 = 2.224 stops, and the code saturates |
///
/// The gain *grows with level* under `gamma_srgb`, so the same parameter is a
/// photometric control in one space and a display operation in the other. The
/// project's default is `linear` (SPEC §3), which is the only one of the two
/// where the number on the filter means what it says.
#[test]
fn exposure_means_something_else_in_gamma_space() {
    let setting = Setting {
        exposure: 1.0,
        ..Setting::default()
    };

    for value in [0.10f32, 0.25, 0.50] {
        let mut values = [value, value, value];
        setting.apply(&mut values);
        assert_eq!(values[0], value * 2.0, "the multiplication is the same");

        // In linear light that multiplication *is* a stop: luminance ratio exactly
        // two. Under `gamma_srgb` the same number is a code, and the ratio of
        // luminances is the ratio of the transfer function at the two codes.
        let linear_ratio = values[0] / value;
        assert_eq!(linear_ratio, 2.0, "linear light doubles exactly");

        let decode = film_render::colour::srgb_to_linear;
        let ratio = decode(values[0]) / decode(value);
        let stops = ratio.log2();
        let want = match value {
            0.10 => 1.724,
            0.25 => 2.072,
            _ => 2.224,
        };
        assert!(
            (stops - want).abs() < 0.01,
            "+1 stop on {value} is {stops:.3} stops in gamma space, not 1.0 \
             (expected {want})"
        );
    }
}

/// One stop is a factor of two, and the factor is a power of the count rather
/// than the count itself.
#[test]
fn a_stop_is_a_factor_of_two() {
    for (stops, factor) in [
        (0.0f32, 1.0f32),
        (1.0, 2.0),
        (2.0, 4.0),
        (-1.0, 0.5),
        (3.0, 8.0),
    ] {
        let mut values = [0.25f32, 0.25, 0.25];
        Setting {
            exposure: stops,
            ..Setting::default()
        }
        .apply(&mut values);
        assert_eq!(values[0], 0.25 * factor, "{stops} stops is x{factor}");
    }
}

/// The order is the one the module states, and two of the parameters do not
/// commute — so an implementation that put gamma first would give a different
/// picture, not a rounding.
///
/// `exposure +1` then `gamma 2` on 0.25: `(0.25 * 2)^2 = 0.25`. The other way
/// round: `(0.25^2) * 2 = 0.125`. Both are exact in `f32`.
#[test]
fn the_grade_order_is_the_one_that_is_stated() {
    let both = Setting {
        exposure: 1.0,
        gamma: 2.0,
        ..Setting::default()
    };
    let mut values = [0.25f32, 0.25, 0.25];
    both.apply(&mut values);
    assert_eq!(values[0], 0.25, "exposure first, then the transfer");

    // The same numbers in the other order, applied by hand.
    let mut other = [0.25f32, 0.25, 0.25];
    other[0] = 0.25f32.powf(2.0);
    other[0] *= 2.0;
    assert_eq!(other[0], 0.125);
    assert_ne!(values[0], other[0], "the order is observable, not cosmetic");
}

/// A white balance changes the colour and not the exposure.
///
/// Luma is preserved by construction — the gains are divided by their own BT.709
/// luma — and that is the property worth pinning, because a temperature that also
/// brightened the picture would be a second parameter wearing one name. The
/// assertion is at every temperature including the references, and with the
/// published luma coefficients rather than ones invented here.
#[test]
fn a_white_balance_preserves_luma_at_every_temperature() {
    for kelvin in [4000.0f32, 4750.0, 5500.0, 6500.0, 7000.0] {
        let gains = kelvin_gains(kelvin);
        let luma = grade::luma_of(&gains.r, &gains.g, &gains.b);
        assert!(
            (luma - 1.0).abs() < 1e-5,
            "{kelvin} K has luma {luma}, not 1"
        );
    }
    // And the direction: a lower temperature is warmer, so red up and blue down.
    let warm = kelvin_gains(4000.0);
    assert!(warm.r > 1.0, "warm raises red");
    assert!(warm.b < 1.0, "and lowers blue");
    let cool = kelvin_gains(7000.0);
    assert!(cool.r < 1.0, "cool lowers red");
    assert!(cool.b > 1.0, "and raises blue");
}

/// **The reference temperature is the neutral one**, and the gains there are one
/// to within the published matrix's precision rather than exactly.
///
/// Worked out on paper: the daylight locus at 6500 K is `(0.3127790, 0.3291836)`,
/// which is the published chromaticity of D65 to about `1e-4`; through the
/// six-decimal XYZ matrix it comes back as a white whose BT.709 luma is
/// `1.00004`, not one. That is a property of a six-decimal table, so the gains at
/// the reference are within `1e-4` of one — and the reason an *unset* temperature
/// is exactly nothing is the neutral guard in `apply_pixel`, not this function.
#[test]
fn the_reference_temperature_is_neutral() {
    let (x, y) = grade::daylight_locus(grade::REFERENCE_KELVIN);
    assert!(
        (x - 0.3127).abs() < 0.0002 && (y - 0.3290).abs() < 0.0002,
        "the daylight locus at 6500 K is ({x}, {y}), and D65 is (0.3127, 0.3290)"
    );
    let gains = kelvin_gains(grade::REFERENCE_KELVIN);
    for value in [gains.r, gains.g, gains.b] {
        assert!(
            (value - 1.0).abs() < 1e-4,
            "the reference gain is {value}, not 1"
        );
    }
    // Which is why the guard exists: a grade that does not mention temperature
    // is bit-exactly the input, as `a_neutral_grade_changes_nothing_bit_for_bit`
    // asserts, rather than the input times `1.0000001`.
    assert!(Setting::default().is_neutral());
    assert_ne!(
        Setting::default().temperature,
        0.0,
        "the neutral is 6500, not zero"
    );
}

/// The daylight locus is one curve with two published branches, and they agree
/// where they meet. A day that jumped at 7000 K would be a discontinuity in a
/// white balance, and no gate would see it.
#[test]
fn the_daylight_locus_is_continuous_at_7000_kelvin() {
    let below = grade::daylight_locus(6999.9);
    let at = grade::daylight_locus(7000.0);
    let above = grade::daylight_locus(7000.1);
    assert!((below.0 - at.0).abs() < 1e-3 && (below.1 - at.1).abs() < 1e-3);
    assert!((above.0 - at.0).abs() < 1e-3 && (above.1 - at.1).abs() < 1e-3);
}

/// Outside the range the locus is defined for, the value is held rather than
/// extrapolated — the same rule `Curve::evaluate` follows past its keys, for the
/// same reason: a held white balance is visible and an extrapolated one is a
/// colour nobody chose.
#[test]
fn a_temperature_outside_the_locus_range_is_held() {
    assert_eq!(grade::daylight_locus(2000.0), grade::daylight_locus(4000.0));
    assert_eq!(grade::daylight_locus(9000.0), grade::daylight_locus(7000.0));
    let gains = kelvin_gains(2000.0);
    assert_eq!(gains, kelvin_gains(4000.0), "and the gains with it");
}

/// A warm temperature is the number the CIE locus and the published matrix give.
///
/// Worked out on paper: at 5000 K the locus gives `x = 0.3457410`,
/// `y = 0.3586660`; `X = x/y = 0.9639636` and `Z = (1 - x - y)/y = 0.8241456` with
/// `Y = 1`. Through the six-decimal matrix that is
/// `R = 1.17570, G = 0.97602, B = 0.72081`, whose luma is `1.00004`; dividing
/// through by the same computation at 6500 K and then by their own luma gives
/// `R = 1.1762, G = 0.9757, B = 0.7219` — about 18% more red and 28% less blue,
/// which is what 5000 K is against a 6500 K reference.
///
/// The tolerance is four thousandths, which is the precision of the hand
/// arithmetic rather than of the formula: the invariant above is the load-bearing
/// assertion and this one is the regression pin.
#[test]
fn a_warm_temperature_is_the_hand_derived_white_balance() {
    let gains = kelvin_gains(5000.0);
    assert!(
        (gains.r - 1.1762).abs() < 0.004,
        "red gain is {}, expected 1.1762",
        gains.r
    );
    assert!(
        (gains.g - 0.9757).abs() < 0.004,
        "green gain is {}, expected 0.9757",
        gains.g
    );
    assert!(
        (gains.b - 0.7219).abs() < 0.004,
        "blue gain is {}, expected 0.7219",
        gains.b
    );
}

/// Saturation and contrast at one are the identity, and a fractional gamma does
/// not turn an out-of-gamut value into a `NaN`.
///
/// `v.powf(0.5)` on a negative value is `NaN`, and a `NaN` pixel is the one thing
/// no quality gate can see: every comparison against it is false. So the transfer
/// is only applied where it is defined, and a negative working value — which the
/// matrix is documented to produce — passes through rather than being invented.
#[test]
fn a_fractional_gamma_does_not_invent_a_colour() {
    let setting = Setting {
        gamma: 0.5,
        ..Setting::default()
    };
    let mut values = [0.25f32, -0.5, 0.0];
    setting.apply(&mut values);
    assert_eq!(values[0], 0.5, "sqrt(0.25)");
    assert_eq!(values[1], -0.5, "a negative passes through, unchanged");
    assert_eq!(values[2], 0.0);
    assert!(values.iter().all(|v| v.is_finite()));
}

/// Saturation is a slope about luma, and at one it does nothing; a saturation of
/// zero is a complete desaturation to the luma, which is the definition.
#[test]
fn saturation_is_a_slope_about_luma() {
    let mut grey = [0.25f32, 0.25, 0.25];
    Setting {
        saturation: 0.0,
        ..Setting::default()
    }
    .apply(&mut grey);
    for value in grey {
        assert_eq!(value, 0.25, "grey is already its own luma");
    }

    let mut colour = [1.0f32, 0.0, 0.0];
    Setting {
        saturation: 0.0,
        ..Setting::default()
    }
    .apply(&mut colour);
    // Luma of pure BT.709 red is 0.2126.
    assert!(
        (colour[0] - 0.2126).abs() < 1e-6,
        "pure red desaturates to its luma, {}",
        colour[0]
    );
    assert!((colour[1] - 0.2126).abs() < 1e-6);
    assert!((colour[2] - 0.2126).abs() < 1e-6);
}

/// A grade is only applied where the layer covers, because grading a hole is not
/// a no-op.
#[test]
fn a_grade_skips_the_pixels_the_layer_does_not_cover() {
    let mut values = [0.5f32; 9];
    let covered = [true, false, true];
    Setting {
        brightness: 0.25,
        ..Setting::default()
    }
    .apply_covered(&mut values, &covered);
    assert_eq!(values[0], 0.75, "the first covered pixel is graded");
    assert_eq!(values[3], 0.5, "the hole is left exactly as it was");
    assert_eq!(values[4], 0.5);
    assert_eq!(values[5], 0.5);
    assert_eq!(values[6], 0.75, "and the third pixel, which is covered");
    assert_eq!(values[8], 0.75);
}

/// A grade animates, and it animates the picture rather than only the number.
#[test]
fn an_animated_exposure_animates_the_picture() {
    let mut grade = Grade {
        exposure: Property::from_curve(curve(Interp::Linear, vec![k(0, 0.0), k(10, 1.0)])),
        ..Grade::default()
    };
    let picture = [0.25f32, 0.25, 0.25];
    for (frame, want) in [(0i64, 0.25f32), (5, 0.353_553_4), (10, 0.5)] {
        let setting = grade.at(Frame(frame));
        let mut values = picture;
        setting.apply(&mut values);
        assert!(
            (values[0] - want).abs() < 1e-6,
            "frame {frame}: {} is not {want}",
            values[0]
        );
    }
}

/// A film that asks for no grading and a film that asks for the neutral value
/// produce the same layer, and the four parameters the IR carries all reach the
/// compositor.
#[test]
fn the_ir_filter_reaches_every_parameter_it_names() {
    let mut clip = clip("c1", "a", 0, 24, 0);
    clip.filters.push(Filter::ColorAdjust {
        brightness: Some(0.1),
        contrast: Some(1.5),
        saturation: Some(0.25),
        gamma: Some(2.0),
    });
    let setting = Grade::from_clip(&clip).at(Frame(0));
    assert!((setting.brightness - 0.1).abs() < 1e-6);
    assert!((setting.contrast - 1.5).abs() < 1e-6);
    assert!((setting.saturation - 0.25).abs() < 1e-6);
    assert!((setting.gamma - 2.0).abs() < 1e-6);
    // The two the IR has no carrier for stay at their neutral values, which is
    // stated in `Grade::from_clip` rather than left to be discovered.
    assert_eq!(setting.exposure, 0.0);
    assert_eq!(setting.temperature, grade::REFERENCE_KELVIN);
}

/// The whole of the IR's geometry surface lowers to the same four properties, and
/// a static filter and a one-key curve are the same transform.
#[test]
fn a_static_filter_and_a_curve_reach_the_same_transform() {
    let mut static_clip = clip("static", "a", 0, 24, 0);
    static_clip.filters.push(Filter::Rotate { degrees: 90.0 });
    static_clip.filters.push(Filter::Crop {
        w: 32,
        h: 32,
        x: 8,
        y: 8,
    });
    let mut animated = clip("animated", "a", 0, 24, 0);
    animated.filters.push(Filter::Motion(Motion {
        rotate: Some(curve(Interp::Linear, vec![k(0, 90.0), k(24, 90.0)])),
        crop: Some(film_ir::CropCurve {
            w: curve(Interp::Linear, vec![k(0, 32.0), k(24, 32.0)]),
            h: curve(Interp::Linear, vec![k(0, 32.0), k(24, 32.0)]),
            x: Some(curve(Interp::Linear, vec![k(0, 8.0), k(24, 8.0)])),
            y: Some(curve(Interp::Linear, vec![k(0, 8.0), k(24, 8.0)])),
        }),
        ..Motion::default()
    }));

    let size = (64u32, 64u32);
    let a = TransformTrack::from_clip(&static_clip).at(Frame(7), size, Scale::FULL);
    let b = TransformTrack::from_clip(&animated).at(Frame(7), size, Scale::FULL);
    assert_eq!(a, b, "a static filter is a one-key curve, on the same path");
    assert_eq!(a.rotate, 90.0);
    assert_eq!(a.window.w, 32);
    assert_eq!(a.pivot, film_exec::geom::centre_of(a.window));
}

/// A static `Filter::Scale` names absolute output pixels, and is resolved against
/// the picture in hand so that a quarter-size view is a quarter of the picture
/// and not a quarter of the canvas.
#[test]
fn an_absolute_scale_is_resolved_against_the_picture_in_hand() {
    let mut clip = clip("c1", "a", 0, 24, 0);
    clip.filters.push(Filter::Scale { w: 32, h: 32 });
    let mut track = TransformTrack::from_clip(&clip);

    let full = track.at(Frame(0), (64, 64), Scale::FULL);
    assert!((full.scale.x - 0.5).abs() < 1e-6, "32 of 64");
    assert!((full.scale.y - 0.5).abs() < 1e-6);

    let quarter = track.at(Frame(0), (16, 16), Scale::new(1, 4).unwrap());
    assert!(
        (quarter.scale.x - 0.5).abs() < 1e-6,
        "32 output pixels of a 16-pixel view is still half of it, not a quarter \
         of the canvas"
    );
}

/// The plan carries the geometry, so `--plan-only` can state what a render will do
/// without running one.
#[test]
fn a_plan_round_trips_through_json_with_its_geometry() {
    let mut clip = clip("c1", "a", 0, 24, 0);
    clip.filters.push(Filter::Motion(Motion {
        x: Some(curve(Interp::Linear, vec![k(0, 0.0), k(24, 48.0)])),
        scale: Some(curve(
            Interp::BSpline,
            vec![k(0, 1.0), k(12, 1.2), k(24, 1.5)],
        )),
        ..Motion::default()
    }));
    let rate = fps("24");
    let film: Film = film_one_asset(
        "m",
        rate,
        64,
        64,
        "src.mkv",
        rate,
        vec![track("V1", TrackKind::Video, vec![clip])],
    );
    let plan = Plan::compile(&film).expect("a plan");
    let json = serde_json::to_string(&plan).expect("a plan is serialisable");
    let back: Plan = serde_json::from_str(&json).expect("and is readable back");
    assert_eq!(back, plan);

    // A deserialised plan starts its cursors at the top of the walk, which is
    // where a fresh render starts anyway, and still answers every frame.
    let mut track = back.layers[0].geometry.clone();
    assert_eq!(track.at(Frame(0), (64, 64), Scale::FULL).pan.x, 0.0);
    assert_eq!(track.at(Frame(24), (64, 64), Scale::FULL).pan.x, 48.0);
    let mut track = back.layers[0].geometry.clone();
    assert_eq!(track.at(Frame(12), (64, 64), Scale::FULL).pan.x, 24.0);
}

/// The transform a track resolves is a value, and a value can be checked against
/// what a caller asked for without touching a pixel.
#[test]
fn a_resolved_transform_reads_the_way_the_ir_wrote_it() {
    let mut track = TransformTrack::identity();
    track.pan_x = Property::from_curve(curve(Interp::Linear, vec![k(0, 0.0), k(10, 100.0)]));
    track.pan_y = Property::from_curve(curve(Interp::Linear, vec![k(0, 0.0), k(10, -50.0)]));
    let transform = track.at(Frame(10), (200, 100), Scale::FULL);
    assert_eq!(transform.pan, Point { x: 100.0, y: -50.0 });
    assert!(!transform.is_identity((200, 100)));
    assert!(track.rewinds() == 0, "a forward sweep");
}

// ===========================================================================
// End to end, through ffmpeg
// ===========================================================================

/// **A pan moves the picture in an actual render.** The live defect, end to end.
///
/// Everything above proves the transform. This proves the *pipeline*, which is
/// where the defect lived: the old renderer accepted `Motion.x`, cut the clip into
/// spans at its own keyframe boundaries, spent real filter chains on it, never read
/// it, and exited 0. A unit test on the transform would have passed against that
/// bug, because the bug was that nothing called the transform at all.
///
/// So this renders. A static source with one white bar at x = 10, and a
/// `Motion.x` running 0 -> 24 across frames 0..24 — one pixel per frame, so every
/// frame is an exact integer shift. The source does not move, so the only thing
/// that can move the bar is the pan, and the last frame's position is checked
/// against the curve rather than against a hand-written 24.
///
/// The keys stop at frame 24 and the last *rendered* frame is 23, so the last
/// frame's pan is 23 pixels and not 24. That is SPEC C1 rather than a rounding
/// detail: a 24-frame clip is frames `0..24`, and the key at 24 is the value at the
/// end of the clip, which is not a frame anybody sees. Writing the assertion as
/// `10 + 23` and then discovering it was 23 is the shape of the bug this phase
/// exists to close, in miniature.
#[test]
fn a_pan_moves_the_picture_in_a_real_render() {
    let Some(_) = support::require_ffmpeg() else {
        return;
    };
    const WIDTH: u32 = 64;
    const HEIGHT: u32 = 32;
    const BAR_AT: u32 = 10;
    const FRAMES: i64 = 24;

    let root = support::scratch("pan-render");
    // Written into the root the decoder will join the asset path onto, which is
    // not the process's working directory.
    let source = root.join("src.mkv");
    // A bar that does not move between frames, so a difference between two
    // rendered frames can only have come from the transform.
    support::run_ffmpeg(&[
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        &format!("color=c=black:s={WIDTH}x{HEIGHT}:r=24"),
        "-frames:v",
        "24",
        "-vf",
        &format!("drawbox=x={BAR_AT}:y=0:w=4:h={HEIGHT}:color=white:t=fill"),
        "-c:v",
        "ffv1",
        "-pix_fmt",
        "yuv420p",
        &source.display().to_string(),
    ]);

    let authored = curve(Interp::Linear, vec![k(0, 0.0), k(FRAMES, FRAMES as f64)]);
    let mut c = clip("c1", "a", 0, FRAMES, 0);
    c.filters.push(Filter::Motion(Motion {
        x: Some(authored.clone()),
        ..Motion::default()
    }));
    let rate = fps("24");
    let film = film_one_asset(
        "pan",
        rate,
        WIDTH,
        HEIGHT,
        "src.mkv",
        rate,
        vec![track("V1", TrackKind::Video, vec![c])],
    );
    let plan = Plan::compile(&film).expect("a plan");

    let view = film_exec::View::scaled((WIDTH, HEIGHT), Scale::FULL, film_exec::Working::Linear);
    let mut renderer =
        film_exec::Renderer::new(plan, &root, view, film_exec::DecodeConfig::default());
    let frames: Vec<film_exec::Canvas> = renderer
        .frames(Frame(0)..Frame(FRAMES))
        .expect("a window")
        .map(|frame| frame.expect("a frame"))
        .collect();
    assert_eq!(frames.len() as i64, FRAMES, "every frame was composited");

    // Where is the bar? The brightest column of a row, which is the bar's interior:
    // limited-range white decodes to 1.0 and black to 0.0, so a threshold of one
    // half separates them with a wide margin for the 4:2:0 reduction.
    let bar_at = |canvas: &film_exec::Canvas| -> u32 {
        let y = HEIGHT / 2;
        (0..WIDTH)
            .find(|x| {
                let index = ((y as usize * WIDTH as usize) + *x as usize) * 3;
                canvas.working_values()[index] > 0.5
            })
            .unwrap_or_else(|| panic!("no bar in frame {}", canvas.timeline.0))
    };

    // Every frame, against the curve, not just the two ends. One pixel per frame
    // is a claim that a whole film either keeps or does not.
    for (local, canvas) in frames.iter().enumerate() {
        let want = BAR_AT + authored.evaluate(Frame(local as i64)) as u32;
        assert_eq!(
            bar_at(canvas),
            want,
            "frame {local}: the bar is not where the curve put it"
        );
    }
    assert_ne!(
        frames[0].checksum(),
        frames[FRAMES as usize - 1].checksum(),
        "and the two ends are not the same picture, which is the whole defect"
    );
}
