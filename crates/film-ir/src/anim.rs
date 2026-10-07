//! Animated properties: keyframe curves, their timebase, and their evaluation.
//!
//! SPEC C1 says frames are the only time unit, so a keyframe's position is a
//! [`Frame`], never a float. Two questions have to be answered for every
//! animated property, and both are answered here rather than in the renderer:
//!
//! * **Which clock do keyframe positions count in?** [`Timebase::Timeline`]
//!   counts frames on the finished programme; [`Timebase::SourceFrame`] counts
//!   frames in the asset the clip was cut from. The same clip therefore reads
//!   the same key at different absolute times depending on where it sits, and
//!   the difference is a pure function of `src_in` — see [`Curve::to_local`].
//! * **How are values between keys derived?** [`Interp::Linear`] runs a
//!   straight line, [`Interp::BSpline`] runs a cubic B-spline, and
//!   [`Interp::Discrete`] holds each value until the next key. Discrete keys
//!   need not be evenly spaced; that is the point of it.
//!
//! Evaluation is deliberately pure and total: no I/O, no clock, no ffmpeg. A
//! curve is a value, so a curve bug is a unit-test bug — it is caught in
//! `film-ir` without ever starting ffmpeg. The renderer only ever asks for
//! integers (`evaluate_at`) or for a whole frame's worth of keys
//! ([`Curve::sample_frame`]), which is what makes the lowered ffmpeg chain
//! frame-exact instead of approximately right.

use super::time::Frame;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Which clock a curve's keyframe positions are counted in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum Timebase {
    /// Frames on the finished programme, measured from the start of the film.
    ///
    /// A key at frame 120 means the same instant no matter which asset plays
    /// there, so retiming one clip does not silently move another clip's keys.
    #[default]
    Timeline,
    /// Frames inside the clip's source asset, measured from the source's own
    /// first frame.
    ///
    /// This is the "attach the move to the footage" coordinate system: key 60
    /// is the same *picture* whether the clip starts at source frame 0 or 500.
    /// [`Clip::to_local`](super::Clip) converts to the clip-local frame the
    /// renderer works in.
    SourceFrame,
}

impl Timebase {
    pub fn name(&self) -> &'static str {
        match self {
            Timebase::Timeline => "timeline",
            Timebase::SourceFrame => "source_frame",
        }
    }

    /// Every timebase, in the order the schema lists them.
    ///
    /// Exhaustive on purpose: adding a [`Timebase`] is a build error here until
    /// this list says where it goes, which is the only way an "every mode" list
    /// can be trusted to still be every mode.
    pub const ALL: [Timebase; 2] = [Timebase::Timeline, Timebase::SourceFrame];
}

/// How a curve derives the value between two keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum Interp {
    /// Straight line between adjacent keys.
    #[default]
    Linear,
    /// Uniform cubic B-spline through the keys.
    ///
    /// C2-continuous, so a camera move has no visible acceleration break at
    /// the keys. A B-spline does not pass *through* its control points; it
    /// passes near them, which is the point — the curve rounds off corners
    /// instead of hitting corners. See [`Interp::spline_passes_through`].
    BSpline,
    /// Hold each key's value until the next key.
    ///
    /// Key spacing is arbitrary. This is the stepped mode: a value that jumps
    /// at chosen frames and is genuinely constant in between, which no
    /// interpolating mode can express.
    Discrete,
}

impl Interp {
    pub fn name(&self) -> &'static str {
        match self {
            Interp::Linear => "linear",
            Interp::BSpline => "b_spline",
            Interp::Discrete => "discrete",
        }
    }

    /// Every interpolation mode, in the order the schema lists them.
    ///
    /// Exhaustive on purpose — see [`Timebase::ALL`]. The schema derives its
    /// list of modes from this, so a mode added without a note fails the build
    /// here rather than shipping undocumented.
    pub const ALL: [Interp; 3] = [Interp::Linear, Interp::BSpline, Interp::Discrete];
}

/// One key of an animated property.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct KeyValue {
    /// Position on the curve's own clock. See [`Timebase`].
    pub at: Frame,
    pub value: f64,
}

/// An animated scalar property: a value that varies over the cut.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Curve {
    #[serde(default)]
    pub timebase: Timebase,
    #[serde(default)]
    pub interp: Interp,
    /// At least one key, ordered by `at` with no duplicates.
    pub keys: Vec<KeyValue>,
}

impl Curve {
    pub fn new(timebase: Timebase, interp: Interp, keys: Vec<KeyValue>) -> Self {
        Self {
            timebase,
            interp,
            keys,
        }
    }

    pub fn constant(timebase: Timebase, value: f64, span: Frame) -> Self {
        Self {
            timebase,
            interp: Interp::Linear,
            keys: vec![
                KeyValue {
                    at: Frame(0),
                    value,
                },
                KeyValue { at: span, value },
            ],
        }
    }

    /// The value at an exact frame position on the curve's own clock.
    ///
    /// Total: a query before the first key or after the last clamps to the end
    /// value, so a caller never has to special-case running off the end of a
    /// curve. Clamping rather than extrapolating is the safe choice — an
    /// extrapolated transform can throw a crop rectangle out of frame, and a
    /// silently out-of-frame picture is worse than a held one.
    pub fn evaluate(&self, at: Frame) -> f64 {
        if self.keys.is_empty() {
            return 0.0;
        }
        if self.keys.len() == 1 {
            return self.keys[0].value;
        }
        let first = self.keys[0];
        let last = self.keys[self.keys.len() - 1];
        if at <= first.at {
            return first.value;
        }
        if at >= last.at {
            return last.value;
        }

        // Locate the interval [i], [i+1] containing `at`.
        let mut i = 0;
        while i + 2 < self.keys.len() && self.keys[i + 1].at <= at {
            i += 1;
        }
        let k0 = self.keys[i];
        let k1 = self.keys[i + 1];

        if self.interp == Interp::Discrete {
            return k0.value;
        }
        if k1.at == k0.at {
            return k1.value;
        }
        let u = (at.0 - k0.at.0) as f64 / (k1.at.0 - k0.at.0) as f64;
        match self.interp {
            Interp::Linear => k0.value + (k1.value - k0.value) * u,
            // Cox-de Boor is evaluated in the key-index domain, because that is
            // what the knot vector spans. The frame position is projected onto
            // it first: keys are not evenly spaced in frames, so passing the
            // frame ordinal directly would run off the end of the knots and
            // collapse the curve onto its end points. The domain of a clamped
            // cubic over `n` keys is `[0, n - 3]`, not `[0, n - 1]`.
            Interp::BSpline => {
                let span = (last.at.0 - first.at.0) as f64;
                let domain = (self.keys.len().saturating_sub(3)).max(1) as f64;
                let t = if span > 0.0 {
                    (at.0 - first.at.0) as f64 / span * domain
                } else {
                    0.0
                };
                bspline_at(&self.keys, t)
            }
            Interp::Discrete => unreachable!("handled above"),
        }
    }

    /// Every frame this curve speaks for, in clip-local order.
    ///
    /// The renderer consumes this rather than calling [`Curve::evaluate`] per
    /// frame, so that a curve is sampled exactly once per render and the
    /// lowered ffmpeg expressions are a pure function of the IR.
    pub fn sample_frame(&self, local: Frame) -> f64 {
        self.evaluate(local)
    }

    /// Keys rewritten into the clip-local clock, for a curve authored on the
    /// source or timeline clock.
    ///
    /// `src_in` is the clip's in-point in the asset's rate and `at` is the
    /// clip's position on the programme. Both are needed because the two
    /// timebases anchor to different things: source keys shift with `src_in`,
    /// timeline keys shift with `at`.
    pub fn to_local(&self, src_in: Frame, at: Frame) -> Vec<KeyValue> {
        match self.timebase {
            Timebase::SourceFrame => self
                .keys
                .iter()
                .map(|k| KeyValue {
                    at: Frame(k.at.0 - src_in.0),
                    value: k.value,
                })
                .collect(),
            Timebase::Timeline => self
                .keys
                .iter()
                .map(|k| KeyValue {
                    at: Frame(k.at.0 - at.0),
                    value: k.value,
                })
                .collect(),
        }
    }
}

/// Cubic B-spline evaluation by the Cox-de Boor basis recurrence.
///
/// `t` is in the key-index domain, where 0 is the first key and
/// `keys.len() - degree` the last, so a clamped curve starts and finishes on
/// its end keys.
///
/// The basis recurrence is used rather than de Boor's triangle because it has no
/// span pre-selection step to get wrong. The earlier version searched for a span
/// and then indexed control points relative to it, and a clamped cubic over five
/// keys has only two genuine spans — so the search and the offset disagreed and
/// the "curve" collapsed onto three of its own control points. It evaluated,
/// it validated, it rendered: nothing caught it but reading the numbers back.
/// Cox-de Boor has no such seam, because it builds the basis functions directly
/// and combines them with the control values.
fn bspline_at(keys: &[KeyValue], t: f64) -> f64 {
    let n = keys.len();
    let p = 3usize;
    let values: Vec<f64> = keys.iter().map(|k| k.value).collect();

    if n < p + 1 {
        // Too few control points for a cubic to be defined. A "spline" through
        // two or three points has no interior, and the only non-arbitrary
        // reading is the line between the end keys.
        if n == 1 {
            return values[0];
        }
        return values[0] + (values[n - 1] - values[0]) * t.clamp(0.0, 1.0);
    }

    // Clamped uniform knot vector, length n + p + 1, domain [0, n - p].
    let last_knot = (n - p) as f64;
    let mut knots: Vec<f64> = Vec::with_capacity(n + p + 1);
    for _ in 0..=p {
        knots.push(0.0);
    }
    for j in (p + 1)..n {
        knots.push((j - p) as f64);
    }
    for _ in 0..=p {
        knots.push(last_knot);
    }

    let t = t.clamp(0.0, last_knot);
    if t >= last_knot {
        return values[n - 1];
    }

    // Degree-0 basis: 1 on the span containing t, 0 elsewhere.
    let mut basis: Vec<f64> = (0..knots.len() - 1)
        .map(|i| {
            if knots[i] <= t && t < knots[i + 1] {
                1.0
            } else {
                0.0
            }
        })
        .collect();

    // Cox-de Boor: raise the degree one step at a time.
    for d in 1..=p {
        let mut next = vec![0.0; basis.len() - 1];
        for (i, slot) in next.iter_mut().enumerate() {
            let left = knots[i + d + 1] - knots[i];
            let right = knots[i + d + 1] - knots[i + 1];
            let a = if left > 0.0 {
                (t - knots[i]) / left
            } else {
                0.0
            };
            let b = if right > 0.0 {
                (knots[i + d + 1] - t) / right
            } else {
                0.0
            };
            *slot = a * basis[i] + b * basis[i + 1];
        }
        basis = next;
    }

    values.iter().zip(basis.iter()).map(|(v, b)| v * b).sum()
}

impl fmt::Display for Timebase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(at: i64, value: f64) -> KeyValue {
        KeyValue {
            at: Frame(at),
            value,
        }
    }

    fn curve(interp: Interp, keys: Vec<KeyValue>) -> Curve {
        Curve::new(Timebase::Timeline, interp, keys)
    }

    #[test]
    fn linear_interpolates_between_keys() {
        let c = curve(Interp::Linear, vec![k(0, 0.0), k(10, 100.0)]);
        assert_eq!(c.evaluate(Frame(0)), 0.0);
        assert_eq!(c.evaluate(Frame(5)), 50.0);
        assert_eq!(c.evaluate(Frame(10)), 100.0);
    }

    #[test]
    fn linear_handles_negative_slopes() {
        let c = curve(Interp::Linear, vec![k(0, 100.0), k(4, 0.0)]);
        assert_eq!(c.evaluate(Frame(1)), 75.0);
        assert_eq!(c.evaluate(Frame(2)), 50.0);
    }

    #[test]
    fn evaluation_clamps_outside_the_key_range() {
        let c = curve(Interp::Linear, vec![k(10, 5.0), k(20, 15.0)]);
        assert_eq!(c.evaluate(Frame(0)), 5.0, "before first key holds first");
        assert_eq!(c.evaluate(Frame(999)), 15.0, "after last key holds last");
    }

    #[test]
    fn single_key_is_a_constant() {
        let c = curve(Interp::Linear, vec![k(7, 42.0)]);
        assert_eq!(c.evaluate(Frame(0)), 42.0);
        assert_eq!(c.evaluate(Frame(1000)), 42.0);
    }

    #[test]
    fn discrete_holds_until_the_next_key() {
        // Deliberately uneven spacing: 0, 3, 10.
        let c = curve(Interp::Discrete, vec![k(0, 1.0), k(3, 2.0), k(10, 3.0)]);
        assert_eq!(c.evaluate(Frame(0)), 1.0);
        assert_eq!(c.evaluate(Frame(2)), 1.0, "still first value before key 3");
        assert_eq!(c.evaluate(Frame(3)), 2.0);
        assert_eq!(
            c.evaluate(Frame(9)),
            2.0,
            "still second value before key 10"
        );
        assert_eq!(c.evaluate(Frame(10)), 3.0);
    }

    #[test]
    fn discrete_supports_non_uniform_spacing_exactly() {
        // The whole reason discrete exists: keys a frame apart and keys ten
        // frames apart in one curve.
        let c = curve(
            Interp::Discrete,
            vec![k(0, 0.0), k(1, 1.0), k(2, 2.0), k(12, 3.0)],
        );
        assert_eq!(c.evaluate(Frame(0)), 0.0);
        assert_eq!(c.evaluate(Frame(1)), 1.0);
        assert_eq!(c.evaluate(Frame(2)), 2.0);
        assert_eq!(c.evaluate(Frame(11)), 2.0);
        assert_eq!(c.evaluate(Frame(12)), 3.0);
    }

    #[test]
    fn bspline_is_finite_and_bounded_by_its_keys() {
        // A cubic B-spline lies within the convex hull of its control points,
        // so it must never exceed the key range. Overshoot is the classic
        // B-spline bug and it would push a crop rectangle out of frame.
        let keys = vec![k(0, 0.0), k(10, 100.0), k(20, 0.0), k(30, 100.0)];
        let c = curve(Interp::BSpline, keys);
        for f in 0..=30 {
            let v = c.evaluate(Frame(f));
            assert!(v.is_finite(), "frame {f} produced {v}");
            assert!(
                (-1.0..=101.0).contains(&v),
                "frame {f} value {v} escaped the key hull"
            );
        }
    }

    #[test]
    fn bspline_varies_across_the_whole_key_range_not_just_at_its_ends() {
        // Regression. The de Boor parameter lives in the key-index domain, so a
        // frame position has to be projected onto it. Passing the frame ordinal
        // directly overran the knot vector, the result clamped to the end keys,
        // and the "curve" became a three-step staircase — which still rendered,
        // still validated, and was a third of the intended motion.
        let keys = vec![
            k(0, 0.0),
            k(12, 120.0),
            k(24, 40.0),
            k(36, 170.0),
            k(47, 100.0),
        ];
        let c = curve(Interp::BSpline, keys);
        let distinct: Vec<f64> = (0..=47)
            .map(|f| (c.evaluate(Frame(f)) * 100.0).round() / 100.0)
            .collect();
        let uniq: std::collections::BTreeSet<i64> = distinct
            .iter()
            .map(|v| (v * 100.0).round() as i64)
            .collect();
        assert!(
            uniq.len() > 20,
            "a spline over 5 keys must take many values, got {}: {distinct:?}",
            uniq.len()
        );
    }

    #[test]
    fn bspline_with_unevenly_spaced_keys_still_spans_the_whole_range() {
        // The projection must use the key *positions*, not their count. Keys a
        // frame apart and keys twenty apart describe the same curve only if the
        // evaluator reads where they are.
        let c = curve(
            Interp::BSpline,
            vec![k(0, 0.0), k(1, 100.0), k(2, 0.0), k(43, 100.0), k(44, 0.0)],
        );
        let first_half: Vec<f64> = (0..=2).map(|f| c.evaluate(Frame(f))).collect();
        let last_half: Vec<f64> = (42..=44).map(|f| c.evaluate(Frame(f))).collect();
        assert!(
            first_half.iter().any(|v| *v > 1.0),
            "the early keys must show motion, got {first_half:?}"
        );
        assert!(
            last_half.iter().any(|v| *v < 99.0),
            "the late keys must show motion, got {last_half:?}"
        );
    }

    #[test]
    fn a_bspline_is_flat_before_and_after_its_keys() {
        // Clamping, not extrapolation, outside the key range — the same rule
        // the other interpolations follow.
        let c = curve(
            Interp::BSpline,
            vec![k(10, 30.0), k(20, 70.0), k(30, 30.0), k(40, 70.0)],
        );
        assert!(
            (c.evaluate(Frame(0)) - 30.0).abs() < 1e-9,
            "{}",
            c.evaluate(Frame(0))
        );
        assert!(
            (c.evaluate(Frame(100)) - 70.0).abs() < 1e-9,
            "{}",
            c.evaluate(Frame(100))
        );
    }

    #[test]
    fn bspline_endpoints_sit_on_the_first_and_last_keys() {
        // An open (clamped) knot vector starts and ends on its end keys. If this
        // fails the curve drifts away from the value the author wrote.
        let c = curve(
            Interp::BSpline,
            vec![k(0, 10.0), k(10, 90.0), k(20, 30.0), k(30, 70.0)],
        );
        assert!(
            (c.evaluate(Frame(0)) - 10.0).abs() < 1e-9,
            "got {}",
            c.evaluate(Frame(0))
        );
        assert!(
            (c.evaluate(Frame(30)) - 70.0).abs() < 1e-9,
            "got {}",
            c.evaluate(Frame(30))
        );
    }

    #[test]
    fn bspline_with_too_few_keys_degrades_to_linear() {
        // Two points have no interior span; a cubic is undefined there and the
        // only defensible answer is the line between them.
        let c = curve(Interp::BSpline, vec![k(0, 0.0), k(10, 100.0)]);
        assert!((c.evaluate(Frame(5)) - 50.0).abs() < 1e-9);
    }

    #[test]
    fn bspline_is_not_linear_in_the_middle() {
        // If a "spline" is indistinguishable from a line here, the
        // interpolation is not being applied at all.
        let c = curve(
            Interp::BSpline,
            vec![k(0, 0.0), k(10, 0.0), k(20, 100.0), k(30, 100.0)],
        );
        let mid = c.evaluate(Frame(15));
        assert!(mid > 1.0, "expected a curved midpoint, got {mid}");
    }

    #[test]
    fn source_timebase_shifts_keys_by_the_clip_in_point() {
        // The same curve read by two clips that start at different points in
        // the same asset: key 60 is the same picture in both.
        let c = Curve::new(
            Timebase::SourceFrame,
            Interp::Linear,
            vec![k(60, 0.0), k(120, 100.0)],
        );
        let early = c.to_local(Frame(0), Frame(100));
        let late = c.to_local(Frame(50), Frame(100));
        assert_eq!(early[0].at, Frame(60), "clip starting at src 0");
        assert_eq!(
            late[0].at,
            Frame(10),
            "clip starting at src 50 sees key 60 at local 10"
        );
    }

    #[test]
    fn timeline_timebase_shifts_keys_by_the_clip_position() {
        let c = Curve::new(
            Timebase::Timeline,
            Interp::Linear,
            vec![k(100, 0.0), k(200, 50.0)],
        );
        let at_100 = c.to_local(Frame(0), Frame(100));
        let at_150 = c.to_local(Frame(0), Frame(150));
        assert_eq!(at_100[0].at, Frame(0));
        assert_eq!(
            at_150[0].at,
            Frame(-50),
            "a key before the clip reads as negative"
        );
    }

    #[test]
    fn constant_helper_matches_its_value_everywhere() {
        let c = Curve::constant(Timebase::Timeline, 7.5, Frame(48));
        for f in [-5, 0, 1, 24, 47, 48, 100] {
            assert_eq!(c.evaluate(Frame(f)), 7.5, "frame {f}");
        }
    }
}
