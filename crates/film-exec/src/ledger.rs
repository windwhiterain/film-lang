//! Exact integer time arithmetic: which source frame is on screen at which
//! timeline frame, and how long a clip lasts.
//!
//! SPEC C1 says frames are the canonical unit, and this module is the only place
//! in the compositor where a quantity becomes one. Three properties are
//! load-bearing:
//!
//! * **Exactness.** A clip's timeline length is
//!   `ceil(source_frames × film.num × asset.den / (asset.num × film.den × speed))`
//!   evaluated on `i128`, never on `f64`. The old renderer computed the same
//!   shape as `frames -> seconds -> frames` in four separate places, and
//!   `Clip::timeline_frames` was reimplemented independently inside
//!   `Film::total_frames`; two copies of an approximation can drift, and the plan
//!   and the schedule must not be two copies of anything.
//! * **Exactness for animated speed too.** `film_ir::Speed::mean()` is a
//!   trapezoidal estimate, so every clip with a speed ramp had an approximate
//!   length. Here the length is the number of timeline frames it takes to
//!   *consume* the source, accumulated frame by frame in integers — which is
//!   also the only definition that cannot disagree with what the compositor will
//!   later do, since it is the loop the compositor runs.
//! * **Ceiling, not rounding.** `ceil` rather than `round`, because the kernel's
//!   job is to put every selected source frame on screen: a length that rounded
//!   down drops the last frame of a clip, and one that rounded up asks the
//!   decoder for a frame past `src_out`. Both are silent. Ceil agrees with
//!   `Clip::timeline_frames` on every input where that function was exact —
//!   that is, wherever the exact duration is a whole number of frames — and
//!   differs from it by at most one frame everywhere else.
//!
//! Overflow is a value, not a panic: every operation here is checked, and a clip
//! positioned near `i64::MAX` frames returns [`ExecError`] rather than wrapping
//! into a negative length that would then schedule itself backwards.

use std::ops::Range;

use film_ir::{Curve, Fps, Frame, Interp};
use serde::{Deserialize, Serialize};

use crate::ExecError;
use crate::plan::{Plan, SpeedSpec};

/// The denominator every planned speed is expressed over.
///
/// A speed arrives as an `f64` and has to become a rational before anything
/// downstream can be exact, because a rate multiplies frame counts and a product
/// of a `f64` and an integer is only a `f64` again. `1 << 20` is about a
/// millionth of a rate — finer than any speed a person writes in a `.film` file,
/// and a power of two, so the quantisation is exact in binary floating point and
/// cannot itself introduce drift.
///
/// This is the *whole* quantisation budget of the ledger. Everything after it is
/// integer arithmetic on `i128`.
pub const SPEED_DEN: i64 = 1 << 20;

/// The largest clip length this module will lay out, in frames.
///
/// Two reasons, and they are the same reason. A clip's length comes from consuming
/// its source one frame at a time, so the walk's cost *is* the clip's length in
/// frames — a ceiling is therefore a runtime ceiling, not just a sanity check.
/// `1 << 26` frames is 31 days at 24fps, which no film is, so nothing real is
/// refused; and a claim beyond it gets an error in arithmetic rather than a
/// process that appears to hang.
pub const MAX_CLIP_FRAMES: i64 = 1 << 26;

/// An exact rational on `i128`, used only where a rate has to become a frame
/// count.
///
/// Every operation is checked. The alternative — `wrapping_*`, or `f64` — is
/// precisely the class of bug this module exists to remove.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rational {
    num: i128,
    /// Always positive.
    den: i128,
}

impl Rational {
    pub fn new(num: i128, den: i128) -> Option<Rational> {
        if den == 0 {
            return None;
        }
        let (num, den) = if den < 0 { (-num, -den) } else { (num, den) };
        Some(Rational { num, den })
    }

    pub fn num(&self) -> i128 {
        self.num
    }

    pub fn den(&self) -> i128 {
        self.den
    }

    pub fn is_integral(&self) -> bool {
        self.num % self.den == 0
    }

    /// Round half away from zero, the rule `Fps::seconds_to_frames` uses.
    pub fn round(&self) -> Option<i128> {
        let quotient = self.num.checked_div(self.den)?;
        let remainder = self.num.checked_rem(self.den)?;
        let doubled = remainder.checked_mul(2)?;
        let magnitude = doubled.abs();
        if magnitude < self.den {
            Some(quotient)
        } else if self.num >= 0 {
            quotient.checked_add(1)
        } else {
            quotient.checked_sub(1)
        }
    }

    /// The smallest whole number that is at least this value.
    pub fn ceil(&self) -> Option<i128> {
        let quotient = self.num.div_euclid(self.den);
        if self.num.rem_euclid(self.den) > 0 {
            quotient.checked_add(1)
        } else {
            Some(quotient)
        }
    }

    pub fn to_f64(&self) -> f64 {
        self.num as f64 / self.den as f64
    }
}

/// The interval a monotone frame walk sits in, for a curve.
///
/// SPEC §6 asks for `O(1)` amortised curve evaluation, and it is available
/// because the pull loop asks for frames in non-decreasing order:
/// `film_ir::Curve::evaluate` finds its interval with
/// `while i + 2 < keys.len() && keys[i + 1].at <= at { i += 1 }`, that loop is
/// monotone in `at`, and so a cursor starting where the last frame ended reaches
/// exactly the same `i` without rescanning. The *value* is then computed from
/// that interval by the same expressions, so this cannot drift from
/// [`Curve::evaluate`] — the test file proves it frame by frame.
///
/// Two honest limits:
///
/// * The cursor is only valid for non-decreasing queries. A backwards query
///   resets it, which is [`CurveCursor::rewind`]; nothing detects a misuse
///   silently, because nothing can.
/// * **B-splines are not cursorised.** `Curve::evaluate` routes `b_spline`
///   through a private Cox-de Boor basis that `film_ir` does not expose, and
///   the interval search it runs first feeds only the `k1.at == k0.at` guard,
///   which cannot fire for keys the validator has already ordered. So for a
///   spline this calls `Curve::evaluate` — which stays the semantic authority —
///   at `O(keys)` per frame. SPEC §6's `O(1)` claim is therefore true for
///   `linear` and `discrete` curves and **not** for `b_spline`, and making it
///   true needs `film-ir` to publish the spline evaluation.
#[derive(Debug, Clone)]
pub struct CurveCursor<'a> {
    curve: &'a Curve,
    /// The interval `evaluate` would have selected. Meaningless for splines,
    /// which do not use it.
    interval: usize,
}

impl<'a> CurveCursor<'a> {
    pub fn new(curve: &'a Curve) -> Self {
        CurveCursor { curve, interval: 0 }
    }

    /// Start from a known interval instead of the first one.
    ///
    /// How [`SourceTracker`] keeps a cursor across frames without *storing* a
    /// borrow: it keeps the interval index and hands it back here, so the tracker
    /// stays a plain owned value with no lifetime and the walk is still incremental.
    pub fn with_interval(curve: &'a Curve, interval: usize) -> Self {
        CurveCursor {
            curve,
            interval: interval.min(curve.keys.len().saturating_sub(2)),
        }
    }

    /// Forget the walk. Required before a query that moves backwards.
    pub fn rewind(&mut self) {
        self.interval = 0;
    }

    /// The interval the cursor currently sits in.
    pub fn interval(&self) -> usize {
        self.interval
    }

    /// The value at `at`, bit-identical to `curve.evaluate(at)`.
    ///
    /// `at` must not be lower than the previous query's `at`.
    pub fn at(&mut self, at: Frame) -> f64 {
        let curve = self.curve;
        if curve.keys.is_empty() {
            return 0.0;
        }
        if curve.keys.len() == 1 {
            return curve.keys[0].value;
        }
        let first = curve.keys[0];
        let last = curve.keys[curve.keys.len() - 1];
        if at <= first.at {
            return first.value;
        }
        if at >= last.at {
            return last.value;
        }
        if curve.interp == Interp::BSpline {
            return curve.evaluate(at);
        }

        let len = curve.keys.len();
        while self.interval + 2 < len && curve.keys[self.interval + 1].at <= at {
            self.interval += 1;
        }
        let k0 = curve.keys[self.interval];
        let k1 = curve.keys[self.interval + 1];
        if curve.interp == Interp::Discrete {
            return k0.value;
        }
        if k1.at == k0.at {
            return k1.value;
        }
        let u = (at.0 - k0.at.0) as f64 / (k1.at.0 - k0.at.0) as f64;
        k0.value + (k1.value - k0.value) * u
    }

    /// The speed at a clip-local frame, in quantised units over `SPEED_DEN`.
    ///
    /// Rounds to the quantisation grid rather than truncating, so a key written
    /// as `0.5` lands on exactly `0.5` and not on `0.499999`. A key at or below
    /// zero clamps to one quantum: a zero rate is not a legal speed, and a
    /// silent zero would make a clip's length infinite rather than wrong.
    pub fn speed_at(&mut self, local: Frame) -> i64 {
        let scaled = (self.at(local) * SPEED_DEN as f64).round();
        if scaled < 1.0 {
            1
        } else if scaled > i64::MAX as f64 {
            i64::MAX
        } else {
            scaled as i64
        }
    }
}

/// One layer's timing, in exact integers.
///
/// `denom` is the common denominator every source position is expressed over:
/// `film.num × asset.den × SPEED_DEN`. A position is a numerator over that
/// denominator, so the position arithmetic never rounds — only the *frame* chosen
/// from it does, once, at the end.
#[derive(Debug, Clone, PartialEq)]
pub struct LayerTiming {
    at: Frame,
    len: Frame,
    src_in: Frame,
    src_out: Frame,
    asset_fps: Fps,
    film_fps: Fps,
    speed: SpeedSpec,
    denom: i128,
    /// The per-frame numerator increment, for a constant speed. Zero for a
    /// curve, which has no single increment.
    increment: i128,
    /// `src_frames × denom`: the position at which the source is fully consumed.
    budget: i128,
}

impl LayerTiming {
    /// Resolve one clip's timing, including its exact length.
    ///
    /// The length is computed here rather than passed in: it is an output of the
    /// arithmetic, and a caller that could supply it would be a second,
    /// unchecked copy of the one number every other component depends on.
    pub fn new(
        at: Frame,
        src_in: Frame,
        src_out: Frame,
        asset_fps: Fps,
        film_fps: Fps,
        speed: SpeedSpec,
    ) -> Result<LayerTiming, ExecError> {
        let src_frames = src_out.0.saturating_sub(src_in.0).max(0);
        let denom = film_fps.num as i128 * asset_fps.den as i128 * SPEED_DEN as i128;
        let budget =
            (src_frames as i128)
                .checked_mul(denom)
                .ok_or(ExecError::ArithmeticOverflow {
                    what: "source budget",
                    layer_local: src_frames,
                })?;

        let increment = match &speed {
            SpeedSpec::Constant { num } => (*num as i128)
                .checked_mul(asset_fps.num as i128)
                .and_then(|n| n.checked_mul(film_fps.den as i128))
                .ok_or(ExecError::ArithmeticOverflow {
                    what: "source increment",
                    layer_local: 0,
                })?,
            SpeedSpec::Curve(_) => 0,
        };

        let frames = match &speed {
            SpeedSpec::Constant { num } => {
                // source_frames × film.num × asset.den / (asset.num × film.den × speed)
                let numerator = (src_frames as i128)
                    .checked_mul(asset_fps.den as i128)
                    .and_then(|n| n.checked_mul(film_fps.num as i128))
                    .and_then(|n| n.checked_mul(SPEED_DEN as i128))
                    .ok_or(ExecError::ArithmeticOverflow {
                        what: "clip length",
                        layer_local: src_frames,
                    })?;
                let denominator = (asset_fps.num as i128)
                    .checked_mul(film_fps.den as i128)
                    .and_then(|d| d.checked_mul(*num as i128))
                    .ok_or(ExecError::ArithmeticOverflow {
                        what: "clip length",
                        layer_local: src_frames,
                    })?;
                Rational::new(numerator, denominator)
                    .and_then(|r| r.ceil())
                    .ok_or(ExecError::ArithmeticOverflow {
                        what: "clip length",
                        layer_local: src_frames,
                    })?
            }
            SpeedSpec::Curve(curve) => consume(curve, budget, asset_fps, film_fps)?,
        };

        let len = i64::try_from(frames).ok().filter(|f| *f <= MAX_CLIP_FRAMES);
        Ok(LayerTiming {
            at,
            len: Frame(len.ok_or(ExecError::ClipTooLong {
                frames: frames.to_string(),
            })?),
            src_in,
            src_out,
            asset_fps,
            film_fps,
            speed,
            denom,
            increment,
            budget,
        })
    }

    /// How many timeline frames this clip occupies.
    pub fn len(&self) -> Frame {
        self.len
    }

    /// The exact duration as a rational, for a constant speed.
    ///
    /// The reference the length came from. `None` for a curve, whose length has
    /// no such closed form — it is defined by consumption.
    pub fn exact_len(&self) -> Option<Rational> {
        match &self.speed {
            SpeedSpec::Constant { num } => {
                let src_frames = self.src_out.0.saturating_sub(self.src_in.0).max(0) as i128;
                let numerator = src_frames
                    .checked_mul(self.asset_fps.den as i128)?
                    .checked_mul(self.film_fps.num as i128)?
                    .checked_mul(SPEED_DEN as i128)?;
                let denominator = (self.asset_fps.num as i128)
                    .checked_mul(self.film_fps.den as i128)?
                    .checked_mul(*num as i128)?;
                Rational::new(numerator, denominator)
            }
            SpeedSpec::Curve(_) => None,
        }
    }

    /// The first timeline frame after this clip's last.
    pub fn end(&self) -> Option<Frame> {
        self.at.checked_add(self.len)
    }

    pub fn at(&self) -> Frame {
        self.at
    }

    pub fn src_in(&self) -> Frame {
        self.src_in
    }

    pub fn src_out(&self) -> Frame {
        self.src_out
    }

    pub fn speed(&self) -> &SpeedSpec {
        &self.speed
    }

    pub fn asset_fps(&self) -> Fps {
        self.asset_fps
    }

    pub fn film_fps(&self) -> Fps {
        self.film_fps
    }

    /// A cursor at the clip's first frame.
    pub fn tracker(&self) -> SourceTracker {
        SourceTracker {
            local: Frame(0),
            position: 0,
            interval: 0,
        }
    }

    /// The source frame to show at a clip-local frame, computed from scratch.
    ///
    /// The definition. [`SourceTracker`] carries the same arithmetic forward frame
    /// by frame, and the test file proves they agree; this one exists so that
    /// "the tracker is faster" is a measured claim rather than an assertion.
    pub fn source_frame_at(&self, local: Frame) -> Result<Frame, ExecError> {
        Ok(self.frame_for(self.position_at(local)?))
    }

    /// The accumulated position numerator at `local`.
    fn position_at(&self, local: Frame) -> Result<i128, ExecError> {
        if local.0 <= 0 {
            return Ok(0);
        }
        if self.increment > 0 {
            // Analytic: `local × increment` is the sum of `local` equal
            // increments, which is what the walk accumulates. The test file
            // checks this against the walk for every local frame.
            return self.increment.checked_mul(local.0 as i128).ok_or(
                ExecError::ArithmeticOverflow {
                    what: "source position",
                    layer_local: local.0,
                },
            );
        }
        let mut tracker = self.tracker();
        tracker.advance(self, local)?;
        Ok(tracker.position)
    }

    /// The numerator increment for one timeline frame at a given speed.
    fn step(&self, speed_num: i64) -> i128 {
        speed_num as i128 * self.asset_fps.num as i128 * self.film_fps.den as i128
    }

    /// The source frame a position numerator names.
    ///
    /// Rounds to the nearest source frame — the same rule
    /// `Fps::seconds_to_frames` uses, so a 1:1 clip maps frame to frame — and
    /// clamps to the clip's own range. The clamp is not defensive noise: it is
    /// what makes the last live frame of a clip show the last source frame
    /// rather than run off the end of the asset.
    fn frame_for(&self, position: i128) -> Frame {
        let whole = position.div_euclid(self.denom);
        let remainder = position.rem_euclid(self.denom);
        let rounded = if remainder * 2 >= self.denom {
            whole + 1
        } else {
            whole
        };
        let last = (self.src_out.0 - self.src_in.0 - 1).max(0);
        Frame(self.src_in.0 + rounded.clamp(0, last as i128) as i64)
    }
}

/// The reference length for a speed ramp: consume the source one frame at a
/// time.
///
/// This is what a clip with an animated speed *means* — the number of frames it
/// takes to play the whole source — and it is the loop the compositor runs, so
/// the plan cannot promise a length the renderer will not deliver. Linear in the
/// clip's own length, at plan time, on `i128`: it costs nothing measurable and it
/// is never on the per-frame path.
fn consume(curve: &Curve, budget: i128, asset_fps: Fps, film_fps: Fps) -> Result<i128, ExecError> {
    if budget <= 0 {
        return Ok(0);
    }
    let mut cursor = CurveCursor::new(curve);
    let mut position = 0i128;
    let mut k = 0i64;
    while position < budget {
        let step = (cursor.speed_at(Frame(k)) as i128)
            .checked_mul(asset_fps.num as i128)
            .and_then(|n| n.checked_mul(film_fps.den as i128))
            .ok_or(ExecError::ArithmeticOverflow {
                what: "source increment",
                layer_local: k,
            })?;
        position = position
            .checked_add(step)
            .ok_or(ExecError::ArithmeticOverflow {
                what: "source position",
                layer_local: k,
            })?;
        k += 1;
        if k > MAX_CLIP_FRAMES {
            return Err(ExecError::ClipTooLong {
                frames: "over".to_string(),
            });
        }
    }
    Ok(k as i128)
}

/// Where a layer's source pointer is as the pull loop advances it.
///
/// Owns three integers and borrows nothing, so the renderer can hold one per live
/// layer in a plain map — there is no borrow of the timing, and therefore no way
/// for a tracker to outlive or outlived-by the plan it was reading. The timing is
/// passed in at each step; the *state* is what survives between steps.
///
/// The point is that frames are asked for in non-decreasing order, so the walk
/// never goes back: one `i128` add per frame for a constant speed, one curve
/// interval step per frame for a ramp. SPEC §6 asks for `O(1)` amortised, and this
/// is where that is spent.
#[derive(Debug, Clone, Default)]
pub struct SourceTracker {
    /// The next clip-local frame to consume; `position` is the source position
    /// *before* it.
    local: Frame,
    /// Source position as a numerator over the layer's denominator.
    position: i128,
    /// Where the speed curve's walk had got to. Meaningless for a constant speed.
    interval: usize,
}

impl SourceTracker {
    /// The source frame at the tracker's current clip-local frame.
    pub fn source(&self, timing: &LayerTiming) -> Frame {
        timing.frame_for(self.position)
    }

    pub fn local(&self) -> Frame {
        self.local
    }

    /// How far the source pointer has advanced, in source frames.
    pub fn position(&self) -> i128 {
        self.position
    }

    /// Advance to a clip-local frame and read the source frame.
    ///
    /// `local` must not be lower than the current one. A backwards request is an
    /// error rather than a rewind: it means a caller's frame order is wrong, and
    /// silently re-running the walk would turn a caller bug into a
    /// plausible-looking picture.
    pub fn advance(&mut self, timing: &LayerTiming, local: Frame) -> Result<Frame, ExecError> {
        if local < self.local {
            return Err(ExecError::BackwardsQuery {
                from: self.local.0,
                to: local.0,
            });
        }
        if timing.increment > 0 {
            self.position = timing.increment.checked_mul(local.0 as i128).ok_or(
                ExecError::ArithmeticOverflow {
                    what: "source position",
                    layer_local: local.0,
                },
            )?;
            self.local = local;
            return Ok(timing.frame_for(self.position));
        }

        let curve = match &timing.speed {
            SpeedSpec::Curve(c) => c,
            SpeedSpec::Constant { .. } => unreachable!("a zero increment means a speed curve"),
        };
        let mut cursor = CurveCursor::with_interval(curve, self.interval);
        while self.local < local {
            let step = timing.step(cursor.speed_at(self.local));
            self.position =
                self.position
                    .checked_add(step)
                    .ok_or(ExecError::ArithmeticOverflow {
                        what: "source position",
                        layer_local: local.0,
                    })?;
            self.local = Frame(self.local.0 + 1);
        }
        self.interval = cursor.interval();
        Ok(timing.frame_for(self.position))
    }
}

/// A render window: which timeline frames, and where the window starts.
///
/// **`origin` is the whole reason this type exists.** A preview of `[a, b)` does
/// not start at timeline frame zero, and every consumer that assumed it did
/// reported the right answer at the wrong time: `span_findings` maps a detector's
/// seconds back to timeline frames, so a range render placed every finding by its
/// index within the range. Nothing about that looks wrong — the numbers are all
/// real, they are just attached to the wrong frame. So the window's origin travels
/// with every frame the pull loop produces ([`crate::Canvas::timeline`]), and a
/// consumer that wants to know which frame of the film it is holding has to read
/// it rather than count.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameLedger {
    origin: Frame,
    end: Frame,
    fps: Fps,
    timings: Vec<LayerTiming>,
}

impl FrameLedger {
    /// The layers of `plan`, and the frames the caller asked for.
    ///
    /// The range is clamped to the film: a triptych around the first cut asks for
    /// `a - 1`, and a request that ran off the end is a request for frames that do
    /// not exist. A `start` below zero clamps to zero for the same reason — a
    /// negative timeline frame is not a frame of this film.
    ///
    /// Fallible because it re-derives each layer's timing rather than trusting a
    /// copy held by the plan: the timing comes from the same function the
    /// compiler called, so it cannot drift, and an overflow that somehow survived
    /// plan compilation is reported here instead of being papered over with an
    /// empty layer list.
    pub fn new(plan: &Plan, range: Range<Frame>) -> Result<FrameLedger, ExecError> {
        let origin = Frame(range.start.0.max(0));
        let end = Frame(range.end.0.min(plan.total.0)).max(origin);
        let timings = plan
            .layers
            .iter()
            .map(|l| l.timing(plan.film_fps))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(FrameLedger {
            origin,
            end,
            fps: plan.film_fps,
            timings,
        })
    }

    /// The timeline frame this window's index 0 is. SPEC's `frame_origin`.
    pub fn origin(&self) -> Frame {
        self.origin
    }

    pub fn range(&self) -> Range<Frame> {
        self.origin..self.end
    }

    /// One past the last frame of the window.
    pub fn end(&self) -> Frame {
        self.end
    }

    /// How many frames this window produces.
    pub fn count(&self) -> u64 {
        (self.end.0 - self.origin.0).max(0) as u64
    }

    pub fn fps(&self) -> Fps {
        self.fps
    }

    /// The timeline frame at a position within the window.
    pub fn timeline_at(&self, index: u64) -> Frame {
        Frame(self.origin.0 + index as i64)
    }

    /// Where a timeline frame lands in the window, if it lands at all.
    pub fn index_of(&self, frame: Frame) -> Option<u64> {
        (frame >= self.origin && frame < self.end).then(|| (frame.0 - self.origin.0) as u64)
    }

    pub fn timing(&self, layer: usize) -> Option<&LayerTiming> {
        self.timings.get(layer)
    }

    pub fn timings(&self) -> &[LayerTiming] {
        &self.timings
    }

    /// A serialisable statement of the window, for a report or a plan dump.
    pub fn describe(&self) -> WindowReport {
        WindowReport {
            origin: self.origin.0,
            end: self.end.0,
            count: self.count(),
            fps: self.fps.to_string(),
        }
    }
}

/// What a render window resolved to. Reported, never inferred from a length.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowReport {
    pub origin: i64,
    pub end: i64,
    pub count: u64,
    pub fps: String,
}
