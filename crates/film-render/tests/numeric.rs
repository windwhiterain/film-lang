//! The numeric kernel, pinned.
//!
//! These tests exist because Phase 1 replaces the execution model, and every
//! function here decides a number that the frame compositor will then place
//! pixels on. They are written as expectations rather than as a description of
//! the code: where a rule has a boundary that a refactor could silently cross
//! (`3` is not a reachable crop size, an exactly-matching scaled frame crops
//! rather than pads), the boundary is the assertion.
//!
//! A note on what is *not* pinned, so nobody goes looking for a test that
//! cannot exist: the rounding mode inside [`even_pixel`] is unobservable, and
//! the integer midpoint inside [`delay_millis`] cannot drift towards a tie.
//! Both are documented on the functions themselves, with the reason.

use film_render::numeric::{self, Finish, Fps};

/// Rates that actually occur, plus the odd ones that expose integer arithmetic.
const RATES: [Fps; 8] = [
    Fps { num: 24, den: 1 },
    Fps { num: 25, den: 1 },
    Fps { num: 30, den: 1 },
    Fps {
        num: 24000,
        den: 1001,
    },
    Fps {
        num: 30000,
        den: 1001,
    },
    Fps { num: 3, den: 1 },
    Fps { num: 1001, den: 1 },
    Fps { num: 25, den: 2 },
];

// ------------------------------------------------------------------- canvas

#[test]
fn canvas_even_izes_by_truncation_and_never_below_two() {
    assert_eq!(numeric::canvas(1920, 1080), (1920, 1080), "already even");
    // Truncates, it does not round: 1921 loses one pixel, it does not gain one.
    // This is the opposite of even_pixel, and the pair is the point.
    assert_eq!(
        numeric::canvas(1921, 1081),
        (1920, 1080),
        "odd input drops to the even number below it, never up"
    );
    assert_eq!(
        numeric::canvas(1919, 1079),
        (1918, 1078),
        "truncation is symmetric about an even value"
    );
    // The floor of 2: 4:2:0 cannot carry a dimension of zero or one.
    assert_eq!(numeric::canvas(0, 0), (2, 2));
    assert_eq!(numeric::canvas(1, 1), (2, 2));
    assert_eq!(
        numeric::canvas(3, 1),
        (2, 2),
        "3 floors to 2 rather than to 4"
    );
    assert_eq!(numeric::canvas(1, 3), (2, 2));
    assert_eq!(
        numeric::canvas(2, 2),
        (2, 2),
        "the floor never lifts a real 2"
    );
}

// -------------------------------------------------------------- even_pixel

#[test]
fn even_pixel_never_answers_three() {
    // The floor of 2 is applied *before* the even-ization, so 3 is not a
    // reachable answer at all: 3.0 rounds to 3, the floor keeps it at 3, and
    // the even-ization drops it to 2.
    assert_eq!(numeric::even_pixel(3.0), 2, "3 is unreachable");
    assert_eq!(numeric::even_pixel(2.0), 2);
    assert_eq!(numeric::even_pixel(4.0), 4, "4 is a real even answer");
    assert_eq!(numeric::even_pixel(0.0), 2, "4:2:0 needs a real picture");
    assert_eq!(numeric::even_pixel(1.0), 2);
    assert_eq!(numeric::even_pixel(1.9), 2);
}

#[test]
fn even_pixel_rounds_to_the_nearest_even_number() {
    assert_eq!(
        numeric::even_pixel(101.0),
        100,
        "odd drops to the even below"
    );
    assert_eq!(numeric::even_pixel(100.0), 100, "already even");
    assert_eq!(
        numeric::even_pixel(101.9),
        102,
        "fractional rounds up to even"
    );
    assert_eq!(numeric::even_pixel(99.1), 98);
    // The direction at a tie, which the existing inline test in graph.rs cannot
    // see because 101 is a case where both candidate roundings agree.
    assert_eq!(
        numeric::even_pixel(100.5),
        100,
        "tie rounds down to the even below"
    );
    assert_eq!(
        numeric::even_pixel(102.5),
        102,
        "tie rounds down to the even below"
    );
    assert_eq!(numeric::even_pixel(98.5), 98);
    assert_eq!(numeric::even_pixel(104.5), 104);
}

#[test]
fn even_pixel_ties_land_on_the_nearest_even_number() {
    // Every exact tie, sweeping past the floor: a tie lands on the nearest even
    // number at or above 2. Pinning the tie's *final value* is the only
    // observable thing about rounding here -- half-away-from-zero and half-to-even
    // both reduce to this, because the two integers a tie can produce are
    // consecutive and even-izing maps them onto the same even number.
    let expected = [
        (0.5, 2),
        (1.5, 2),
        (2.5, 2),
        (3.5, 4),
        (4.5, 4),
        (5.5, 6),
        (6.5, 6),
        (7.5, 8),
        (8.5, 8),
        (9.5, 10),
        (101.5, 102),
        (102.5, 102),
        (103.5, 104),
    ];
    for (v, want) in expected {
        assert_eq!(numeric::even_pixel(v), want, "even_pixel({v})");
    }
}

// ------------------------------------------------------------ delay_millis

#[test]
fn delay_millis_rounds_to_the_nearest_millisecond() {
    let fps = Fps { num: 24, den: 1 };
    assert_eq!(numeric::delay_millis(0, fps), 0, "before the programme");
    assert_eq!(
        numeric::delay_millis(-5, fps),
        0,
        "negative is the head, never a wrap"
    );
    assert_eq!(
        numeric::delay_millis(1, fps),
        42,
        "41.67ms rounds, never truncates"
    );
    assert_eq!(numeric::delay_millis(2, fps), 83, "83.33ms rounds down");
    assert_eq!(numeric::delay_millis(3, fps), 125, "125ms is exact");
    assert_eq!(numeric::delay_millis(12, fps), 500);
    assert_eq!(numeric::delay_millis(48, fps), 2000);
    assert_eq!(numeric::delay_millis(97, fps), 4042, "4041.67ms rounds up");
}

#[test]
fn delay_millis_lands_the_ntsc_rate_on_its_own_milliseconds() {
    let ntsc = Fps {
        num: 24000,
        den: 1001,
    };
    // 24 frames of 23.976 is 1001ms exactly -- not 1000, and not 999. The rate
    // and the frame count cancel, so this is an exact integer rather than a
    // rounded one, which is the only reason it reads cleanly.
    assert_eq!(numeric::delay_millis(24, ntsc), 1001);
    assert_eq!(numeric::delay_millis(48, ntsc), 2002);
    assert_eq!(
        numeric::delay_millis(1, ntsc),
        42,
        "one frame is still 41.7ms"
    );
    // The case that separates the rates: at 24fps frame 12 is 500ms, and at
    // 23.976 it is 501. A rate that is silently treated as its rounded decimal
    // would answer 500 here.
    assert_eq!(
        numeric::delay_millis(12, ntsc),
        501,
        "the 1001 denominator must reach the answer, not just the 24000"
    );
    assert_eq!(numeric::delay_millis(12, Fps { num: 24, den: 1 }), 500);
}

#[test]
fn delay_millis_holds_half_up_at_an_odd_rate_near_the_midpoint() {
    // num is odd, so an exact tie cannot exist: `scaled / num == k + 0.5` would
    // need `scaled == num * k + num / 2`, and the right side is not an integer.
    // The closest a value can come is 0.5/num below the midpoint, which at
    // num=1001 is five ten-thousandths of a millisecond -- and it still rounds
    // down, exactly where true half-up puts it. If the integer midpoint were a
    // biased stand-in for the real thing, this is where it would show.
    let odd = Fps { num: 1001, den: 1 };
    assert_eq!(
        numeric::delay_millis(501, odd),
        500,
        "500.4995ms is below the midpoint and rounds down"
    );
    assert_eq!(
        numeric::delay_millis(502, odd),
        501,
        "501.4985ms rounds down"
    );
    // Odd rates that round *up* as well, so the sweep is not only downward.
    assert_eq!(
        numeric::delay_millis(1, Fps { num: 3, den: 1 }),
        333,
        "333.33ms"
    );
    assert_eq!(
        numeric::delay_millis(2, Fps { num: 3, den: 1 }),
        667,
        "666.67ms rounds up"
    );
    assert_eq!(
        numeric::delay_millis(1, Fps { num: 25, den: 1 }),
        40,
        "exact at 25fps"
    );
    assert_eq!(numeric::delay_millis(7, Fps { num: 25, den: 1 }), 280);
}

#[test]
fn delay_millis_is_half_up_for_every_rate_and_frame() {
    // The samples above pin values; this pins the *rule*, so a change of
    // rounding mode anywhere in the implementation is caught even where no
    // hand-written expectation happened to land on it. The exact half-up value
    // is computed here on integers wide enough not to overflow, which is the
    // property the implementation is actually claiming.
    for fps in RATES {
        let num = fps.num as i128;
        let den = fps.den as i128;
        for frames in [
            1i64, 2, 3, 5, 7, 11, 12, 13, 23, 24, 47, 48, 97, 501, 1234, 9999,
        ] {
            let scaled = frames as i128 * 1000 * den;
            let exact_half_up = (2 * scaled + num) / (2 * num);
            assert_eq!(
                numeric::delay_millis(frames, fps),
                exact_half_up as u64,
                "delay_millis({frames}, {}/{})",
                fps.num,
                fps.den
            );
        }
    }
}

// ----------------------------------------------------------- atempo_stages

#[test]
fn atempo_stages_stage_a_rate_into_the_legal_window() {
    let table: [(f64, &[f64]); 8] = [
        (1.0, &[1.0]),
        (0.5, &[0.5]),
        (2.0, &[2.0]),
        (4.0, &[2.0, 2.0]),
        (0.25, &[0.5, 0.5]),
        (8.0, &[2.0, 2.0, 2.0]),
        (0.125, &[0.5, 0.5, 0.5]),
        (3.0, &[2.0, 1.5]),
    ];
    for (speed, want) in table {
        assert_eq!(
            numeric::atempo_stages(speed),
            want,
            "atempo_stages({speed})"
        );
    }
}

#[test]
fn atempo_stage_products_reproduce_the_rate_exactly() {
    // The stages only mean anything if they multiply back to the input. Sweep
    // the awkward ones: exact powers of two, the edges of the window, and the
    // rates just inside and just outside them.
    let mut speeds: Vec<f64> = vec![
        0.0625, 0.125, 0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 2.5, 3.0, 4.0, 6.0, 7.0, 8.0, 16.0,
        32.0,
    ];
    for i in 1..=64 {
        speeds.push(i as f64 / 8.0);
        speeds.push(i as f64 / 1000.0);
        speeds.push(i as f64 * 1.5);
    }
    for speed in speeds {
        let stages = numeric::atempo_stages(speed);
        let product = stages.iter().product::<f64>();
        assert!(
            (product - speed).abs() <= speed * 1e-12,
            "{speed} staged as {stages:?} multiplies to {product}"
        );
        for stage in &stages {
            assert!(
                *stage >= 0.5 - 1e-9 && *stage <= 2.0 + 1e-9,
                "{speed} emitted an illegal stage {stage} in {stages:?}"
            );
        }
        assert!(!stages.is_empty(), "{speed} must stage at least once");
    }
}

#[test]
fn atempo_stages_keep_the_epsilon_at_the_window_edge() {
    // The 1e-9 slack makes both windows closed at their edges, and that is the
    // difference between one stage and two. A rate that is nominally exactly on
    // the edge must not split, or the stage count moves for no visible reason.
    assert_eq!(numeric::atempo_stages(2.0), vec![2.0], "the edge itself");
    assert_eq!(
        numeric::atempo_stages(2.0 + 1e-10),
        vec![2.0 + 1e-10],
        "a ten-billionth over the edge is inside the slack"
    );
    assert_eq!(
        numeric::atempo_stages(2.0 + 1e-9),
        vec![2.0 + 1e-9],
        "the slack itself is still inside"
    );
    assert_eq!(
        numeric::atempo_stages(2.0 + 1e-8),
        vec![2.0, 1.000000005],
        "ten-billionths over is outside the slack and splits"
    );
    // And the same on the way down, where the window edge is 0.5.
    assert_eq!(numeric::atempo_stages(0.5), vec![0.5]);
    assert_eq!(numeric::atempo_stages(0.5 - 1e-10), vec![0.5 - 1e-10]);
    assert_eq!(numeric::atempo_stages(0.5 - 1e-9), vec![0.5 - 1e-9]);
    assert_eq!(
        numeric::atempo_stages(0.5 - 1e-8),
        vec![0.5, 0.99999998],
        "below the lower edge splits"
    );
}

// ------------------------------------------------------------ frame_timebase

#[test]
fn frame_timebase_is_the_exact_rational_and_never_a_decimal() {
    // Inverted from the field order on purpose: a timebase counts ticks per
    // second, so 24fps is 1/24, not 24/1. A swap would still be a valid-looking
    // rational, so only these strings catch it.
    assert_eq!(numeric::frame_timebase(Fps { num: 24, den: 1 }), "1/24");
    assert_eq!(numeric::frame_timebase(Fps { num: 25, den: 1 }), "1/25");
    assert_eq!(
        numeric::frame_timebase(Fps {
            num: 24000,
            den: 1001
        }),
        "1001/24000"
    );
    assert_eq!(
        numeric::frame_timebase(Fps {
            num: 30000,
            den: 1001
        }),
        "1001/30000"
    );
    assert_eq!(
        numeric::frame_timebase(Fps {
            num: 60000,
            den: 1001
        }),
        "1001/60000"
    );
}

#[test]
fn frame_timebase_carries_no_decimal_approximation() {
    // Both fields are u32 and both are printed in full, so the string cannot
    // drift into a float spelling. Assert the shape rather than a value, so it
    // holds for any rate the IR can carry.
    for fps in RATES {
        let tb = numeric::frame_timebase(fps);
        assert!(
            !tb.contains('.'),
            "{tb} is a decimal approximation of {}/{}",
            fps.num,
            fps.den
        );
        assert!(
            !tb.contains('e') && !tb.contains('E'),
            "{tb} is in exponent form for {}/{}",
            fps.num,
            fps.den
        );
        assert_eq!(tb.matches('/').count(), 1, "{tb} is not a single rational");
        let (numerator, denominator) = tb.split_once('/').expect("one slash");
        assert_eq!(
            numerator.parse::<u32>().ok(),
            Some(fps.den),
            "numerator is the stored denominator"
        );
        assert_eq!(denominator.parse::<u32>().ok(), Some(fps.num));
    }
}

// -------------------------------------------------------------------- Finish

#[test]
fn finish_is_chosen_from_the_scaled_size() {
    let f = |w, h, sw, sh| Finish::of_scaled(w, h, sw, sh);
    assert_eq!(f(100, 100, 200, 200), Finish::Crop, "overflows both axes");
    assert_eq!(
        f(100, 100, 120, 80),
        Finish::Aspect,
        "over on one axis only"
    );
    assert_eq!(f(100, 100, 80, 120), Finish::Aspect, "over on the other");
    assert_eq!(f(100, 100, 50, 50), Finish::Pad, "inside both axes");
    assert_eq!(
        f(100, 100, 100, 50),
        Finish::Pad,
        "flush on width, short on height"
    );
    assert_eq!(f(100, 100, 50, 100), Finish::Pad);
}

#[test]
fn finish_crops_on_an_exact_match_because_the_arms_are_ordered() {
    // A scaled frame that lands exactly on the canvas satisfies both the crop
    // arm and the pad arm. It crops, because crop is tested first. Reordering
    // the two arms would be a no-op to every other input and would silently
    // change this one, so it is pinned here.
    assert_eq!(Finish::of_scaled(100, 100, 100, 100), Finish::Crop);
    assert_eq!(Finish::of_scaled(1920, 1080, 1920, 1080), Finish::Crop);
    assert_eq!(
        Finish::of_scaled(2, 2, 2, 2),
        Finish::Crop,
        "even at the floor"
    );
    // One pixel under on either axis is enough to leave the crop arm, because
    // the arm needs *both* axes to be at or over.
    assert_eq!(Finish::of_scaled(100, 100, 100, 98), Finish::Pad);
    assert_eq!(Finish::of_scaled(100, 100, 98, 100), Finish::Pad);
    assert_eq!(
        Finish::of_scaled(100, 100, 100, 102),
        Finish::Crop,
        "flush on one axis and over on the other still crops: the arm is >= on both"
    );
    assert_eq!(Finish::of_scaled(100, 100, 102, 100), Finish::Crop);
    // Aspect needs one axis over *and* the other under.
    assert_eq!(Finish::of_scaled(100, 100, 102, 98), Finish::Aspect);
    assert_eq!(Finish::of_scaled(100, 100, 98, 102), Finish::Aspect);
}
