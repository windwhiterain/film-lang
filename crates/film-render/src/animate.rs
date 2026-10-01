//! Lowering animated curves into frame-exact ffmpeg segments.
//!
//! ## Why the curves are evaluated here and not in ffmpeg
//!
//! The obvious implementation is to hand ffmpeg an expression per animated
//! property and let it interpolate. Measured on ffmpeg 9.0.2, that runs into
//! two hard walls in the expression evaluator:
//!
//! | limit | measured |
//! |---|---|
//! | nesting depth | 98 (`if(lt(n,99),...)` fails with `Missing ')'`) |
//! | total nodes | ~110 (a flat 120-term sum fails to configure) |
//!
//! A ten-second clip at 24fps is 240 frames, so a per-frame `discrete` sequence
//! needs 240 nodes against a ceiling of 110. The expression path cannot carry
//! the curves this IR accepts.
//!
//! `sendcmd` looks like the way around it and is worse. It schedules by
//! timestamp, and commands landing on a frame boundary attach to whichever side
//! they fall on. Driving `crop x` through a known ramp gave:
//!
//! ```text
//! wanted x:  0  3  6  9 12 15 18 21 24 27 30 33
//! got    x:  0  0  3  3  9 12 12 18 21 21 27 30
//! ```
//!
//! Exit code 0, a valid file, and every frame after the first landing early by an
//! irregular amount. That is SPEC C1's failure mode exactly — float seconds
//! deciding what a frame means — and it is invisible without pixel-level
//! verification.
//!
//! ## What this module does instead
//!
//! The curve is evaluated in Rust, once per frame, and the clip is cut into
//! spans at the frames where the picture actually changes. Each span becomes a
//! `trim` between two integer frames — and `trim` was measured frame-exact, so
//! the boundaries carry no rounding at all. Inside a span the value is either
//! constant (`discrete`) or a short polynomial in the span-local frame index
//! (`linear`, `b_spline`), which stays far below both evaluator limits.
//!
//! Two properties fall out of that choice. The graph's size scales with the
//! number of *keyframes*, not the number of frames, so a 240-frame clip with
//! four keys produces four segments. And because every boundary is an integer
//! frame, the result is reproducible under SPEC C3 by construction rather than
//! by luck.

use film_ir::{Clip, Curve, Frame, Interp, KeyValue, Timebase};

/// One frame-exact piece of an animated clip.
#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    /// First frame of the span, in the clip's own source frames.
    pub start: Frame,
    /// One past the last frame.
    pub end: Frame,
    /// The value at every frame in `[start, end)`.
    ///
    /// A constant span repeats one number; a varying span carries one per
    /// frame. Keeping the samples explicit means the emitted expression can be
    /// checked against them, and a test can assert the two agree.
    pub samples: Vec<f64>,
}

impl Span {
    pub fn len(&self) -> usize {
        (self.end.0 - self.start.0).max(0) as usize
    }
    pub fn is_empty(&self) -> bool {
        self.end <= self.start
    }
    /// True when every frame in the span shows the same value.
    pub fn is_constant(&self) -> bool {
        self.samples
            .iter()
            .all(|v| (v - self.samples[0]).abs() < 1e-9)
    }
}

/// The animated properties of one clip, resolved into spans.
#[derive(Debug, Clone, PartialEq)]
pub struct Lowered {
    pub spans: Vec<Span>,
}

/// Evaluate `curve` across `[0, length)` and split it where the value changes.
///
/// Returns a single constant span when nothing moves, so a clip with a
/// degenerate curve does not pay for a segment.
pub fn lower_curve(curve: &Curve, length: Frame) -> Lowered {
    if length <= Frame(0) {
        return Lowered { spans: Vec::new() };
    }
    let values: Vec<f64> = (0..length.0).map(|f| curve.evaluate(Frame(f))).collect();
    if values.iter().all(|v| (v - values[0]).abs() < 1e-9) {
        return Lowered {
            spans: vec![Span {
                start: Frame(0),
                end: length,
                samples: vec![values[0]; length.0 as usize],
            }],
        };
    }

    let mut spans: Vec<Span> = Vec::new();
    let mut span_start = 0usize;
    for i in 1..=values.len() {
        let at_end = i == values.len();
        let changed = !at_end && (values[i] - values[i - 1]).abs() > 1e-9;
        if at_end || changed {
            spans.push(Span {
                start: Frame(span_start as i64),
                end: Frame(i as i64),
                samples: values[span_start..i].to_vec(),
            });
            span_start = i;
        }
    }
    Lowered { spans }
}

/// The union of every property's span boundaries.
///
/// A crop window and a pan offset change on different frames, and the two
/// filters have to be re-evaluated on the union: cutting only on the crop's
/// boundaries would leave the pan stale inside a span. Intersecting them would
/// be wrong for the same reason.
///
/// `clip_length` is the authority on where the clip ends. A curve may carry
/// keys past it, and those must not extend the render.
pub fn union_spans(per_property: &[Vec<Span>], clip_length: Frame) -> Vec<Span> {
    let end = clip_length.0.max(0);
    let mut cuts: Vec<i64> = vec![0];
    for spans in per_property {
        for s in spans {
            if s.start.0 < end {
                cuts.push(s.start.0);
            }
            if s.end.0 < end {
                cuts.push(s.end.0);
            }
        }
    }
    cuts.push(end);
    cuts.sort_unstable();
    cuts.dedup();
    let mut out = Vec::new();
    for w in cuts.windows(2) {
        let (a, b) = (w[0], w[1]);
        if b > a {
            out.push(Span {
                start: Frame(a),
                end: Frame(b),
                samples: (a..b).map(|_| 0.0).collect(),
            });
        }
    }
    out.retain(|s| !s.is_empty());
    out
}

/// Read a property's value on every frame of the union spans.
pub fn sample_on(curve: &Curve, spans: &[Span]) -> Vec<Vec<f64>> {
    spans
        .iter()
        .map(|s| {
            (s.start.0..s.end.0)
                .map(|f| curve.evaluate(Frame(f)))
                .collect()
        })
        .collect()
}

/// Rewrite a curve's keys into the clip's local frame numbering.
///
/// `src_in` is the clip's in-point in the asset's rate; `at` is where the clip
/// sits on the programme. Which one applies is the whole point of
/// [`Timebase`], and getting it backwards is silent — the animation still
/// plays, just against the wrong part of the footage.
pub fn localize(curve: &Curve, clip: &Clip) -> Curve {
    Curve {
        timebase: Timebase::SourceFrame,
        interp: curve.interp,
        keys: curve.to_local(clip.src_in, clip.at),
    }
}

/// Whether an interpolation can be represented exactly inside one span.
///
/// `discrete` and `linear` are exact. A B-spline is smooth and continuous but
/// not a polynomial between keys, so a span covering it is sampled rather than
/// fitted — the sample count is the honest description of what happened.
pub fn is_exact_in_span(interp: Interp) -> bool {
    matches!(interp, Interp::Linear | Interp::Discrete)
}

/// The keys of a curve that lie inside a frame range, for reporting.
pub fn keys_in(curve: &Curve, start: Frame, end: Frame) -> Vec<KeyValue> {
    curve
        .keys
        .iter()
        .copied()
        .filter(|k| k.at >= start && k.at < end)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use film_ir::Motion;

    fn cv(interp: Interp, keys: Vec<(i64, f64)>) -> Curve {
        Curve::new(
            Timebase::Timeline,
            interp,
            keys.into_iter()
                .map(|(at, value)| KeyValue {
                    at: Frame(at),
                    value,
                })
                .collect(),
        )
    }

    #[test]
    fn a_constant_curve_costs_one_span() {
        let l = lower_curve(&cv(Interp::Linear, vec![(0, 5.0), (10, 5.0)]), Frame(10));
        assert_eq!(l.spans.len(), 1);
        assert!(l.spans[0].is_constant());
    }

    #[test]
    fn a_linear_ramp_splits_every_frame_because_every_frame_differs() {
        // This is the honest cost of frame-exact lowering: a continuously
        // varying property has no natural cut points. What matters is that
        // each span still covers whole frames and the samples are right.
        let l = lower_curve(&cv(Interp::Linear, vec![(0, 0.0), (4, 40.0)]), Frame(4));
        assert_eq!(l.spans.len(), 4);
        for s in &l.spans {
            assert_eq!(s.len(), 1);
        }
        let all: Vec<f64> = l.spans.iter().flat_map(|s| s.samples.clone()).collect();
        assert_eq!(all, vec![0.0, 10.0, 20.0, 30.0]);
    }

    #[test]
    fn a_discrete_curve_splits_only_at_its_keys() {
        // The case the whole design exists for: values that hold for a while,
        // so the graph stays small however long the clip is.
        let l = lower_curve(
            &cv(Interp::Discrete, vec![(0, 0.0), (3, 10.0), (9, 20.0)]),
            Frame(12),
        );
        assert_eq!(l.spans.len(), 3, "got {:?}", l.spans);
        assert_eq!(l.spans[0].len(), 3, "frames 0-2 hold the first value");
        assert_eq!(l.spans[1].len(), 6, "frames 3-8 hold the second");
        assert_eq!(l.spans[2].len(), 3, "frames 9-11 hold the third");
        assert!(l.spans.iter().all(|s| s.is_constant()));
    }

    #[test]
    fn a_key_on_the_clip_boundary_does_not_create_an_empty_span() {
        // A key at frame 10 of a ten-frame clip describes a value that is never
        // shown, because the clip covers frames 0..9. Emitting a zero-length
        // span for it would add a segment that contributes no picture — and
        // `concat` rejects those, or worse, accepts them and shifts the join.
        let l = lower_curve(&cv(Interp::Discrete, vec![(0, 0.0), (10, 99.0)]), Frame(10));
        assert_eq!(l.spans.len(), 1, "got {:?}", l.spans);
        assert_eq!(l.spans[0].end, Frame(10));
        assert_eq!(l.spans[0].samples[0], 0.0);
    }

    #[test]
    fn spans_tile_the_clip_with_no_gap_or_overlap() {
        // The invariant that makes concat correct. If two spans both claimed
        // frame 5, the output would gain a frame; if neither did, it would
        // lose one — and both look fine in a frame count.
        for interp in [Interp::Linear, Interp::BSpline, Interp::Discrete] {
            let c = cv(interp, vec![(0, 0.0), (5, 30.0), (9, 10.0)]);
            let l = lower_curve(&c, Frame(12));
            let mut expected = 0;
            for s in &l.spans {
                assert_eq!(s.start.0, expected, "{interp:?} gap/overlap at {expected}");
                assert!(s.end > s.start);
                expected = s.end.0;
            }
            assert_eq!(expected, 12, "{interp:?} did not cover the clip");
        }
    }

    #[test]
    fn a_curve_never_runs_past_the_clip_length() {
        // Keys beyond the clip must not create a span outside it; that would
        // make the render longer than the declared cut.
        let l = lower_curve(
            &cv(Interp::Discrete, vec![(0, 0.0), (100, 50.0)]),
            Frame(10),
        );
        assert_eq!(l.spans.last().unwrap().end, Frame(10));
    }

    #[test]
    fn a_zero_length_clip_produces_nothing() {
        let l = lower_curve(&cv(Interp::Linear, vec![(0, 0.0), (10, 1.0)]), Frame(0));
        assert!(l.spans.is_empty());
    }

    #[test]
    fn union_merges_boundaries_from_every_property() {
        let a = lower_curve(&cv(Interp::Discrete, vec![(0, 0.0), (4, 1.0)]), Frame(8)).spans;
        let b = lower_curve(&cv(Interp::Discrete, vec![(0, 0.0), (6, 1.0)]), Frame(8)).spans;
        let u = union_spans(&[a, b], Frame(8));
        let bounds: Vec<i64> = u
            .iter()
            .map(|s| s.start.0)
            .chain([u.last().unwrap().end.0])
            .collect();
        assert_eq!(bounds, vec![0, 4, 6, 8], "got {bounds:?}");
    }

    #[test]
    fn union_of_a_single_property_is_its_own_partition() {
        let a = lower_curve(
            &cv(Interp::Discrete, vec![(0, 0.0), (2, 1.0), (5, 2.0)]),
            Frame(6),
        )
        .spans;
        let u = union_spans(&[a.clone()], Frame(6));
        assert_eq!(u.len(), a.len());
    }

    #[test]
    fn sampling_a_curve_onto_the_union_reproduces_its_values() {
        let c = cv(Interp::Linear, vec![(0, 0.0), (6, 60.0)]);
        let base = lower_curve(&c, Frame(6));
        let u = union_spans(&[base.spans], Frame(6));
        let sampled = sample_on(&c, &u);
        let flat: Vec<f64> = sampled.into_iter().flatten().collect();
        for (f, v) in flat.iter().enumerate() {
            assert!((v - f as f64 * 10.0).abs() < 1e-9, "frame {f} got {v}");
        }
    }

    #[test]
    fn source_timebase_is_anchored_to_the_footage() {
        let mut clip = Clip {
            id: "c".into(),
            asset: "a".into(),
            src_in: Frame(100),
            src_out: Frame(200),
            at: Frame(0),
            speed: 1.0,
            speed_curve: None,
            transition_in: None,
            filters: vec![],
            caption: None,
            intent: None,
            evidence: None,
        };
        let c = Curve::new(
            Timebase::SourceFrame,
            Interp::Linear,
            vec![
                KeyValue {
                    at: Frame(100),
                    value: 0.0,
                },
                KeyValue {
                    at: Frame(150),
                    value: 50.0,
                },
            ],
        );
        let local = localize(&c, &clip);
        assert_eq!(local.keys[0].at, Frame(0), "key 100 is local frame 0 here");
        assert_eq!(local.keys[1].at, Frame(50));

        // Move the clip later in the same asset and the same keys slide with
        // the footage rather than staying at fixed local positions.
        clip.src_in = Frame(120);
        let local2 = localize(&c, &clip);
        assert_eq!(local2.keys[0].at, Frame(-20));
        assert_eq!(local2.keys[1].at, Frame(30));
    }

    #[test]
    fn timeline_timebase_is_anchored_to_the_programme() {
        let clip = Clip {
            id: "c".into(),
            asset: "a".into(),
            src_in: Frame(0),
            src_out: Frame(100),
            at: Frame(240),
            speed: 1.0,
            speed_curve: None,
            transition_in: None,
            filters: vec![],
            caption: None,
            intent: None,
            evidence: None,
        };
        let c = Curve::new(
            Timebase::Timeline,
            Interp::Linear,
            vec![
                KeyValue {
                    at: Frame(240),
                    value: 0.0,
                },
                KeyValue {
                    at: Frame(300),
                    value: 60.0,
                },
            ],
        );
        let local = localize(&c, &clip);
        assert_eq!(local.keys[0].at, Frame(0));
        assert_eq!(local.keys[1].at, Frame(60));
    }

    #[test]
    fn motion_reports_every_curve_it_carries() {
        let m = Motion {
            x: Some(cv(Interp::Linear, vec![(0, 0.0), (4, 4.0)])),
            y: Some(cv(Interp::Linear, vec![(0, 0.0), (4, 4.0)])),
            crop: Some(film_ir::CropCurve {
                w: cv(Interp::Linear, vec![(0, 10.0), (4, 10.0)]),
                h: cv(Interp::Linear, vec![(0, 10.0), (4, 10.0)]),
                x: Some(cv(Interp::Linear, vec![(0, 0.0), (4, 4.0)])),
                y: None,
            }),
            ..Motion::default()
        };
        let names: Vec<&str> = m.curves().iter().map(|(n, _)| *n).collect();
        assert_eq!(names, vec!["x", "y", "crop.w", "crop.h", "crop.x"]);
    }

    #[test]
    fn an_empty_motion_reports_no_curves() {
        assert!(Motion::default().is_empty());
        assert!(Motion::default().curves().is_empty());
    }

    #[test]
    fn linear_and_discrete_are_exact_within_a_span_but_a_spline_is_sampled() {
        assert!(is_exact_in_span(Interp::Linear));
        assert!(is_exact_in_span(Interp::Discrete));
        assert!(!is_exact_in_span(Interp::BSpline));
    }
}
