//! The curve cursor against `film_ir::Curve::evaluate`.
//!
//! `Curve::evaluate` is the semantic authority for an animated property and this
//! phase does not change it, so it is the oracle here: every frame the compositor
//! will ask for is compared against it, including the frames where the interval
//! walk is most likely to be wrong — the key frames themselves, one before the
//! first key, one after the last, and the second key of a spline.

mod support;

use film_exec::ledger::CurveCursor;
use film_ir::{Curve, Frame, Interp, KeyValue, Timebase};

fn k(at: i64, value: f64) -> KeyValue {
    KeyValue {
        at: Frame(at),
        value,
    }
}

fn curve(interp: Interp, keys: Vec<KeyValue>) -> Curve {
    Curve::new(Timebase::Timeline, interp, keys)
}

fn assert_cursor_matches_evaluate(curve: &Curve, frames: std::ops::RangeInclusive<i64>) {
    let mut cursor = CurveCursor::new(curve);
    for f in frames {
        let got = cursor.at(Frame(f));
        let want = curve.evaluate(Frame(f));
        assert!(
            got.to_bits() == want.to_bits() || got == want,
            "frame {f}: cursor {got} but evaluate {want}"
        );
    }
}

#[test]
fn a_linear_cursor_equals_evaluate_across_every_frame() {
    let c = curve(
        Interp::Linear,
        vec![k(0, 0.0), k(5, 10.0), k(9, -3.5), k(20, 100.0)],
    );
    assert_cursor_matches_evaluate(&c, -5..=25);
}

#[test]
fn a_discrete_cursor_equals_evaluate_across_every_frame() {
    // Uneven spacing on purpose: a stepped curve is where an off-by-one interval is
    // most visible.
    let c = curve(
        Interp::Discrete,
        vec![k(0, 1.0), k(1, 2.0), k(3, 4.0), k(12, 8.0), k(13, 16.0)],
    );
    assert_cursor_matches_evaluate(&c, -2..=20);
}

#[test]
fn a_spline_still_goes_through_evaluate() {
    let c = curve(
        Interp::BSpline,
        vec![
            k(0, 0.0),
            k(12, 120.0),
            k(24, 40.0),
            k(36, 170.0),
            k(47, 100.0),
        ],
    );
    assert_cursor_matches_evaluate(&c, -3..=50);
}

#[test]
fn keys_at_the_boundaries_are_the_hard_cases() {
    for interp in [Interp::Linear, Interp::Discrete, Interp::BSpline] {
        let c = curve(interp, vec![k(10, 5.0), k(20, 15.0), k(30, 25.0)]);
        // One before the first key, the first key, each key, one past the last.
        let mut cursor = CurveCursor::new(&c);
        for f in [9, 10, 11, 19, 20, 21, 29, 30, 31] {
            assert_eq!(
                cursor.at(Frame(f)),
                c.evaluate(Frame(f)),
                "{interp:?} at frame {f}"
            );
        }
    }
}

#[test]
fn a_single_key_curve_is_a_constant_wherever_it_is_asked() {
    let c = curve(Interp::Linear, vec![k(7, 42.0)]);
    assert_cursor_matches_evaluate(&c, -100..=100);
}

#[test]
fn an_empty_curve_evaluates_to_zero_rather_than_panicking() {
    let c = curve(Interp::Linear, vec![]);
    let mut cursor = CurveCursor::new(&c);
    assert_eq!(cursor.at(Frame(3)), 0.0);
    assert_eq!(cursor.at(Frame(0)), 0.0);
}

#[test]
fn a_rewind_makes_a_backwards_query_correct_again() {
    // The cursor is only valid for non-decreasing frames. A caller that knows it
    // went backwards says so, and then the answer is right again — which is the
    // difference between a documented precondition and an undetected one.
    let c = curve(Interp::Linear, vec![k(0, 0.0), k(10, 100.0), k(20, 0.0)]);
    let mut cursor = CurveCursor::new(&c);
    assert_eq!(cursor.at(Frame(15)), 50.0, "the second interval");
    cursor.rewind();
    assert_eq!(cursor.at(Frame(2)), 20.0, "the first interval again");
    assert_eq!(
        cursor.interval(),
        0,
        "a rewind puts the walk back at the start"
    );
}

#[test]
fn the_cursor_advances_rather_than_rescanning() {
    // SPEC §6 asks for `O(1)` amortised. The observable form of that is the
    // interval index: over a forward sweep it only ever increases, and it is one
    // past the keys by the end, so the walk did not restart at every frame.
    let c = curve(
        Interp::Linear,
        (0..40).map(|i| k(i, i as f64 * 1.5)).collect::<Vec<_>>(),
    );
    let mut cursor = CurveCursor::new(&c);
    let mut previous = 0;
    for f in 0..40 {
        cursor.at(Frame(f));
        let now = cursor.interval();
        assert!(now >= previous, "the interval went backwards at frame {f}");
        previous = now;
    }
    assert_eq!(
        previous, 38,
        "40 keys means 39 intervals, and it walked to the last"
    );
}

#[test]
fn the_speed_quantisation_is_exact_for_the_rates_a_person_writes() {
    use film_exec::ledger::SPEED_DEN;
    for speed in [0.25f64, 0.5, 1.0, 1.5, 2.0, 4.0, 0.75, 1.25] {
        let spec = film_exec::SpeedSpec::constant(speed).expect("a positive rate");
        match spec {
            film_exec::SpeedSpec::Constant { num } => {
                assert_eq!(
                    num as f64 / SPEED_DEN as f64,
                    speed,
                    "{speed} must land exactly on the quantisation grid"
                );
            }
            other => panic!("expected a constant rate, got {other:?}"),
        }
    }
}
