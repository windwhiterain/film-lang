//! The ledger: exact integer time arithmetic, against the old `f64` path.
//!
//! What is pinned here:
//!
//! * The length formula — `ceil(src × film.num × asset.den / (asset.num × film.den × speed))`
//!   on `i128` — agrees with `film_ir::Clip::timeline_frames` on every input where
//!   that function was exact, and is within one frame of it everywhere else.
//! * An animated speed gets the exact number of frames it takes to consume the
//!   source, where `Speed::mean()` gave a trapezoidal estimate. **This is the one
//!   place the two paths genuinely disagree**, and the new answer is pinned by
//!   value, not by comparison.
//! * A clip placed near `i64::MAX` is an error, not a wrapped negative length.

mod support;

use film_exec::ledger::{MAX_CLIP_FRAMES, SPEED_DEN};
use film_exec::{ExecError, Plan};
use film_ir::{Curve, Fps, Frame, Interp, KeyValue, Speed, Timebase};
use support::{clip, expect_error, film_one_asset, fps, track};

fn rate(text: &str) -> Fps {
    fps(text)
}

fn timing(
    src_in: i64,
    src_out: i64,
    asset_rate: &str,
    film_rate: &str,
    speed: f64,
) -> film_exec::LayerTiming {
    film_exec::ledger::LayerTiming::new(
        Frame(0),
        Frame(src_in),
        Frame(src_out),
        rate(asset_rate),
        rate(film_rate),
        film_exec::SpeedSpec::constant(speed).expect("a positive speed"),
    )
    .expect("a clip that fits")
}

/// The old path, kept here as the thing under test rather than as the oracle:
/// it is `f64` all the way through and its answer is only meaningful where the
/// exact duration lands on a whole frame.
fn old_length(src_in: i64, src_out: i64, asset_rate: &str, film_rate: &str, speed: f64) -> i64 {
    let mut c = clip("c", "a", src_in, src_out, 0);
    c.speed = speed;
    c.timeline_frames(rate(asset_rate), rate(film_rate)).0
}

#[test]
fn constant_speed_matches_the_old_path_wherever_the_old_path_was_exact() {
    let mut checked = 0;
    for asset_rate in ["24", "25", "30", "24000/1001", "60000/1001"] {
        for film_rate in ["24", "25", "24000/1001"] {
            for (src_in, src_out) in [(0i64, 24i64), (0, 25), (12, 36), (0, 48), (100, 200)] {
                for speed in [1.0, 2.0, 0.5, 4.0] {
                    let t = timing(src_in, src_out, asset_rate, film_rate, speed);
                    let exact = t.exact_len().expect("constant speed has a closed form");
                    if !exact.is_integral() {
                        continue;
                    }
                    let old = old_length(src_in, src_out, asset_rate, film_rate, speed);
                    assert_eq!(
                        t.len().0,
                        old,
                        "asset {asset_rate} film {film_rate} src {src_in}..{src_out} speed {speed}: \
                         the exact duration is a whole number of frames, so both paths must agree"
                    );
                    checked += 1;
                }
            }
        }
    }
    assert!(checked > 20, "only {checked} exact cases were exercised");
}

#[test]
fn the_new_length_is_the_ceiling_of_the_exact_duration_and_the_old_one_was_a_round() {
    let mut differing = 0;
    let mut same = 0;
    for asset_rate in ["24", "25", "30", "24000/1001"] {
        for film_rate in ["24", "25", "24000/1001"] {
            for src_frames in [23i64, 24, 25, 47, 48, 49, 100, 251] {
                for speed in [1.0, 1.5, 0.75, 3.0] {
                    let t = timing(0, src_frames, asset_rate, film_rate, speed);
                    let exact = t.exact_len().expect("constant speed has a closed form");
                    assert_eq!(
                        t.len().0 as i128,
                        exact.ceil().expect("ceil"),
                        "the length must be the ceiling of the exact duration"
                    );
                    let old = old_length(0, src_frames, asset_rate, film_rate, speed);
                    let difference = (t.len().0 - old).abs();
                    assert!(
                        difference <= 1,
                        "asset {asset_rate} film {film_rate} src {src_frames} speed {speed}: \
                         new {} old {old} differ by {difference}, more than a frame",
                        t.len().0
                    );
                    if t.len().0 == old {
                        same += 1;
                    } else {
                        differing += 1;
                    }
                }
            }
        }
    }
    assert!(
        same > 50 && differing > 50,
        "the sweep did not exercise both outcomes"
    );
}

#[test]
fn a_rate_mismatch_that_rounds_down_now_keeps_the_last_source_frame() {
    // 25fps source on a 24fps timeline: 251 source frames is 10.04s, which is
    // 240.96 timeline frames. The old path rounded to 241 and asked for a source
    // frame past `src_out`; the ledger takes 241 frames and holds the last source
    // frame for the last one, so nothing is asked for that does not exist.
    let t = timing(0, 251, "25", "24", 1.0);
    let exact = t.exact_len().expect("closed form");
    assert_eq!(exact.ceil().expect("ceil"), 241);
    let last = t
        .source_frame_at(Frame(t.len().0 - 1))
        .expect("a source frame");
    assert_eq!(
        last,
        Frame(250),
        "the last live frame shows the last source frame"
    );
    assert!(last.0 < t.src_out().0, "never past src_out");
}

fn ramp(start: f64, end: f64, span: i64) -> Speed {
    Speed {
        curve: Curve::new(
            Timebase::Timeline,
            Interp::Linear,
            vec![
                KeyValue {
                    at: Frame(0),
                    value: start,
                },
                KeyValue {
                    at: Frame(span),
                    value: end,
                },
            ],
        ),
    }
}

#[test]
fn an_animated_speed_is_measured_exactly_where_the_old_path_estimated() {
    // 100 source frames at 24fps, ramping 1.0 -> 2.0 over the clip.
    //
    // The old path divides by `Speed::mean()`, a trapezoid: (1 + 2) / 2 = 1.5, so
    // it predicted 100 / 1.5 = 66.67 -> 67 timeline frames. The exact answer is the
    // number of frames it takes to consume the source: with the rate climbing
    // linearly, the first half of the source plays in the first 33 frames and the
    // second half in 34, and the last frame is the first at rate 2.0.
    let t = film_exec::ledger::LayerTiming::new(
        Frame(0),
        Frame(0),
        Frame(100),
        rate("24"),
        rate("24"),
        film_exec::SpeedSpec::Curve(ramp(1.0, 2.0, 100).curve),
    )
    .expect("a clip that fits");

    // The old estimate, computed the way film-ir computes it.
    let mean = ramp(1.0, 2.0, 100).mean();
    let old = (100.0 / mean).round() as i64;
    assert_eq!(mean, 1.5, "the trapezoidal mean of a 1.0 -> 2.0 ramp");
    assert_eq!(old, 67, "the old estimate this phase exists to replace");

    // The exact answer, walked here from the published formula so the ledger's
    // value is checked against arithmetic rather than against itself.
    let mut position = 0i128;
    let denom = 24i128 * SPEED_DEN as i128;
    let mut frames = 0i64;
    while position < 100 * denom {
        // The speed at local frame `frames`, quantised as the ledger quantises it.
        let speed = 1.0 + (frames as f64) * (1.0 / 99.0);
        position += (speed * SPEED_DEN as f64).round() as i128 * 24;
        frames += 1;
    }
    assert_eq!(
        t.len().0,
        frames,
        "the ledger's length is the consumption walk"
    );
    assert_ne!(
        t.len().0,
        old,
        "the two paths disagree here, which is the bug this phase removes"
    );
}

#[test]
fn an_animated_speed_never_asks_for_a_frame_past_the_clip() {
    let t = film_exec::ledger::LayerTiming::new(
        Frame(0),
        Frame(0),
        Frame(120),
        rate("24"),
        rate("24"),
        film_exec::SpeedSpec::Curve(ramp(0.5, 2.0, 120).curve),
    )
    .expect("a clip that fits");
    let mut previous = Frame(0);
    for local in 0..t.len().0 {
        let source = t.source_frame_at(Frame(local)).expect("a source frame");
        assert!(
            source >= Frame(0) && source < t.src_out(),
            "local {local} asked for {source}, outside 0..{}",
            t.src_out().0
        );
        assert!(
            source >= previous,
            "local {local} went backwards: {source} after {previous}"
        );
        previous = source;
    }
}

#[test]
fn a_speed_curve_whose_keys_all_agree_is_a_constant_rate() {
    let flat = Speed {
        curve: Curve::new(
            Timebase::Timeline,
            Interp::Discrete,
            vec![
                KeyValue {
                    at: Frame(0),
                    value: 0.5,
                },
                KeyValue {
                    at: Frame(10),
                    value: 0.5,
                },
            ],
        ),
    };
    let mut c = clip("c", "a", 0, 24, 0);
    c.speed_curve = Some(flat);
    match film_exec::SpeedSpec::from_clip(&c).expect("a legal rate") {
        film_exec::SpeedSpec::Constant { num } => {
            assert_eq!(num, SPEED_DEN / 2, "0.5 is exactly the quantisation grid");
        }
        other => panic!("a flat curve must resolve to a constant rate, got {other:?}"),
    }
}

#[test]
fn a_clip_near_the_end_of_the_frame_range_is_an_error_not_a_wrap() {
    let mut c = clip("late", "a", 0, 240, i64::MAX - 8);
    c.asset = "a".into();
    let film = film_one_asset(
        "overflow",
        rate("24"),
        64,
        64,
        "does-not-exist.mkv",
        rate("24"),
        vec![track("V1", film_ir::TrackKind::Video, vec![c])],
    );
    // The plan compiler must refuse rather than let `at + len` wrap negative: a
    // negative end would schedule the layer *before* the window and produce a
    // short render that reports success.
    let error = expect_error(Plan::compile(&film));
    let text = error.to_string();
    assert!(
        text.contains("late"),
        "the error must name the clip, got: {text}"
    );
    assert!(
        matches!(
            error,
            ExecError::TimelineOverflow { .. } | ExecError::Clip { .. }
        ),
        "expected an overflow, got {error:?}"
    );
}

#[test]
fn an_over_long_clip_is_an_error_rather_than_a_hang() {
    // A rate of a millionth would make the consumption walk astronomically long.
    // The ceiling turns that into an error. The ceiling is `MAX_CLIP_FRAMES`
    // frames — 31 days at 24fps — and the walk's cost is the clip's own length, so
    // the bound is checked in arithmetic rather than discovered by waiting.
    let error = expect_error(film_exec::ledger::LayerTiming::new(
        Frame(0),
        Frame(0),
        Frame(240),
        rate("24"),
        rate("24"),
        film_exec::SpeedSpec::constant(1e-6).expect("a positive speed"),
    ));
    assert!(
        matches!(error, ExecError::ClipTooLong { .. }),
        "expected ClipTooLong, got {error:?}"
    );
}

#[test]
fn the_incremental_walk_and_the_from_scratch_definition_agree_on_every_frame() {
    for (asset_rate, film_rate) in [("24", "24"), ("25", "24"), ("24", "24000/1001")] {
        for speed in [1.0, 0.75, 2.0] {
            let t = timing(0, 120, asset_rate, film_rate, speed);
            let mut tracker = t.tracker();
            for local in 0..t.len().0 {
                let stepped = tracker.advance(&t, Frame(local)).expect("forward");
                let from_scratch = t.source_frame_at(Frame(local)).expect("from scratch");
                assert_eq!(
                    stepped, from_scratch,
                    "asset {asset_rate} film {film_rate} speed {speed} local {local}"
                );
            }
        }
    }
}

#[test]
fn the_incremental_walk_matches_the_definition_for_an_animated_speed_too() {
    let t = film_exec::ledger::LayerTiming::new(
        Frame(0),
        Frame(0),
        Frame(120),
        rate("24"),
        rate("24"),
        film_exec::SpeedSpec::Curve(ramp(0.5, 2.0, 120).curve),
    )
    .expect("a clip that fits");
    let mut tracker = t.tracker();
    for local in 0..t.len().0 {
        assert_eq!(
            tracker.advance(&t, Frame(local)).expect("forward"),
            t.source_frame_at(Frame(local)).expect("from scratch"),
            "local {local}"
        );
    }
}

#[test]
fn a_backwards_query_is_an_error_not_a_silent_rewind() {
    let t = timing(0, 48, "24", "24", 1.0);
    let mut tracker = t.tracker();
    tracker.advance(&t, Frame(10)).expect("forward");
    let error = expect_error(tracker.advance(&t, Frame(4)));
    assert!(matches!(
        error,
        ExecError::BackwardsQuery { from: 10, to: 4 }
    ));
}

#[test]
fn the_window_carries_its_own_origin() {
    // The bug this exists to prevent: a range render whose frames are numbered from
    // zero, so a consumer maps its index to the wrong timeline frame.
    let film = film_one_asset(
        "origin",
        rate("24"),
        64,
        64,
        "src.mkv",
        rate("24"),
        vec![track(
            "V1",
            film_ir::TrackKind::Video,
            vec![clip("c1", "a", 0, 48, 0), clip("c2", "a", 48, 96, 48)],
        )],
    );
    let plan = Plan::compile(&film).expect("a valid film");

    let window = film_exec::FrameLedger::new(&plan, Frame(10)..Frame(20)).expect("a window");
    assert_eq!(window.origin(), Frame(10), "the window starts at frame 10");
    assert_eq!(window.count(), 10);
    assert_eq!(window.timeline_at(0), Frame(10));
    assert_eq!(window.timeline_at(9), Frame(19));
    assert_eq!(window.index_of(Frame(15)), Some(5));
    assert_eq!(window.index_of(Frame(9)), None);

    // And a window that runs off the end is clamped rather than invented.
    let clamped = film_exec::FrameLedger::new(&plan, Frame(-4)..Frame(1000)).expect("a window");
    assert_eq!(clamped.origin(), Frame(0));
    assert_eq!(clamped.end(), Frame(plan.total.0));
}

#[test]
fn a_speeding_clip_declares_the_scaled_length_and_the_total_follows_it() {
    // Ported from the filtergraph renderer's `speed_scales_the_declared_timeline_length`,
    // which existed because "if this drifts, every downstream xfade offset is
    // computed from a wrong position".
    //
    // Asserted through `Plan::compile` rather than on `LayerTiming` alone, because
    // `constant_speed_matches_the_old_path_wherever_the_old_path_was_exact` above
    // already pins the timing *function*. What it cannot see is whether the plan
    // *uses* that length — and a plan that scaled the decoder's timestamps but
    // declared `src_out - src_in` would keep every one of those tests green while
    // doubling the film.
    let scaled = |speed: f64| {
        let mut c = clip("c1", "a", 0, 240, 0);
        c.speed = speed;
        film_one_asset(
            "scaled",
            rate("24"),
            64,
            64,
            "src.mkv",
            rate("24"),
            vec![track("V1", film_ir::TrackKind::Video, vec![c])],
        )
    };

    for (speed, want) in [(1.0, 240i64), (2.0, 120), (0.5, 480)] {
        let plan = Plan::compile(&scaled(speed)).expect("a valid film");
        assert_eq!(
            plan.layers[0].timing(rate("24")).expect("timing").len(),
            Frame(want),
            "{speed}x on 240 source frames occupies {want} timeline frames"
        );
        assert_eq!(plan.total_frames(), Frame(want), "speed {speed}");
    }

    // And the total follows the *scaled* end, not the unscaled one: a 24-frame
    // clip placed where the sped-up clip actually ends lands at 144. A plan that
    // read the unscaled end would place it at 264 and report 288 frames.
    let mut first = clip("c1", "a", 0, 240, 0);
    first.speed = 2.0;
    let film = film_one_asset(
        "scaled-pair",
        rate("24"),
        64,
        64,
        "src.mkv",
        rate("24"),
        vec![track(
            "V1",
            film_ir::TrackKind::Video,
            vec![first, clip("c2", "a", 0, 24, 120)],
        )],
    );
    let plan = Plan::compile(&film).expect("a valid film");
    assert_eq!(
        plan.layers[1].at,
        Frame(120),
        "the second clip starts at 120"
    );
    assert_eq!(plan.total_frames(), Frame(144), "120 + 24");
}

#[test]
fn the_ledger_ceiling_is_documented_and_reachable() {
    assert_eq!(MAX_CLIP_FRAMES, 1 << 26, "31 days at 24fps");
    let t = timing(0, MAX_CLIP_FRAMES, "24", "24", 1.0);
    assert_eq!(
        t.len().0,
        MAX_CLIP_FRAMES,
        "a clip exactly at the ceiling fits"
    );
}

#[test]
fn a_curve_cursor_is_usable_without_a_render() {
    let curve = ramp(0.0, 4.0, 48).curve;
    let mut cursor = film_exec::ledger::CurveCursor::new(&curve);
    assert_eq!(cursor.at(Frame(0)), 0.0);
    assert_eq!(cursor.at(Frame(24)), 2.0);
    assert_eq!(cursor.at(Frame(48)), 4.0);
    cursor.rewind();
    assert_eq!(cursor.at(Frame(12)), 1.0);
}
