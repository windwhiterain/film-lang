//! Time-varying gain: a curve, evaluated per sample.
//!
//! This is the one thing the old renderer could not express. `volume` took a
//! constant `gain_db` and `afade` took an in/out pair of durations, so ducking a
//! music bed under a narration was unavailable — not badly supported,
//! *unavailable*, because there is no curve in either filter. A duck is not a
//! fade: it is a dip that follows the narrator's level and comes back when the
//! narrator stops, and its shape is a property of the edit rather than of the
//! clip's own length.
//!
//! # Why per sample and not per frame
//!
//! The gain is applied **per sample**, and that is the part that matters. At
//! 48 kHz a 24fps frame is 2000 samples, so a gain curve evaluated per frame
//! moves in 41.7 ms steps: a duck would arrive as a staircase, and the staircase
//! is itself an audible artefact on a sustained music bed — a zipper on
//! broadband content, a beat-frequency amplitude modulation on a sustained tone.
//! Audio and video have different clocks (SPEC C1 makes frames the unit for
//! *time*, not for *gain*), and one video frame is not a defensible unit for an
//! amplitude envelope.
//!
//! # Why the curve itself is still read on the frame grid
//!
//! Two decisions that look contradictory and are not:
//!
//! * **The multiplication happens per sample.** `out[n] = x[n] * g(n)`, for
//!   every `n`, with no block size and no envelope follower.
//! * **The curve *value* comes from [`Curve::evaluate`], on the frame grid the
//!   keys are authored on.** The keys' positions are [`Frame`]s, so a sample's
//!   gain is the curve's value at the frame that sample falls in. That is a
//!   deliberate refusal to invent a fractional-frame evaluator here: doing so
//!   would be a second, subtly different copy of the interpolation semantics,
//!   and `film_ir::Curve::evaluate` is already the authority (the same reason
//!   [`crate::property::Property`] defers to it rather than re-deriving it).
//!
//! So a duck curve authored over 48 frames is read at frame resolution and
//! applied at sample resolution. If an IR ever needs a key between two frames,
//! the fix belongs in `film-ir` as a published sub-frame evaluation, not in a
//! private evaluator here.
//!
//! # The IR surface this wants
//!
//! `Filter::Volume` today is `{ gain_db: f64 }` — a constant. Everything here
//! already accepts a curve: [`GainCurve::from_decibels`] takes a `Curve` whose
//! keys are decibels, and [`GainCurve::from_curve`] takes one whose keys are
//! linear multipliers. When `Filter::Volume` gains an animated sibling
//! (`gain_db: f64 | Curve`, or a second `VolumeCurve` variant) the wiring is a
//! `match` arm over the enum and nothing in this file changes — see the report
//! on this phase.

use film_ir::{Curve, Frame};

use crate::audio::frame_of_sample;
use crate::property::Property;

/// Decibels to a linear multiplier.
///
/// `10^(dB/20)` because this is an *amplitude* gain, not a power gain. The
/// wrong exponent is a 3.01 dB error on every volume in the film, which is
/// small enough to pass a gate and large enough to be wrong.
pub fn decibels_to_linear(db: f64) -> f64 {
    10.0_f64.powf(db / 20.0)
}

/// A linear multiplier to decibels.
pub fn linear_to_decibels(linear: f64) -> f64 {
    if linear <= 0.0 {
        // `-inf` is the honest answer for "no signal at all", and it is also
        // what makes a duck to zero reachable: a curve can hold a key at 0.0.
        f64::NEG_INFINITY
    } else {
        20.0 * linear.log10()
    }
}

/// A gain that may vary over the clip, with its own cursor.
///
/// A thin wrapper over [`Property`], and thin on purpose: `Property` is already
/// "one animated scalar, evaluated per frame through a cursor", already folds a
/// constant curve to a constant, already rewinds on a backwards query, and is
/// already the single answer for geometry and grading. A second animated-scalar
/// type here would be a second thing to keep in agreement with it.
///
/// # One convention: the curve is held in decibels
///
/// The stored curve's values are **decibels**, and the conversion to a linear
/// multiplier happens on *read*, in [`GainCurve::at`]. That single choice fixes
/// two things that a "convert the keys up front" version gets wrong:
///
/// * **Interpolation happens in decibels**, which is the right domain for a duck.
///   A straight line from `0` to `-12` dB is a straight line in the curve, and
///   the halfway gain is `10^(-6/20) = 0.501`. Converting the keys first and then
///   interpolating gives the halfway *amplitude* `0.794` instead — an audibly
///   different duck that spends most of its travel near the quiet end.
/// * **The constant fold is safe.** `Property::from_curve` folds a constant
///   curve to its first key's value verbatim. On a curve of decibels that is
///   `-6.0`, and converting *after* the fold gives `10^(-6/20) = 0.501187`. Had
///   the keys been converted first, the fold would have seen linear values —
///   also fine — but the ordering is what makes it a question worth answering,
///   and doing the conversion on read means the fold and the interpolation can
///   never see a different unit from [`GainCurve::at`].
///
/// Decibels are also the unit `Filter::Volume { gain_db }` already uses, so
/// `curve()` hands a plan report back exactly what the IR wrote.
#[derive(Debug, Clone, PartialEq)]
pub struct GainCurve {
    /// Values in decibels. The constant fold and the cursor are `Property`'s.
    property: Property,
}

impl Default for GainCurve {
    /// Unity. A clip with no `Volume` filter is not attenuated.
    fn default() -> GainCurve {
        GainCurve::unity()
    }
}

impl GainCurve {
    /// A gain of exactly one, forever: `0.0` dB.
    pub fn unity() -> GainCurve {
        GainCurve {
            property: Property::constant(0.0),
        }
    }

    /// A constant gain, written the way the IR writes it.
    pub fn decibels(db: f64) -> GainCurve {
        GainCurve {
            property: Property::constant(db),
        }
    }

    /// A constant linear multiplier, converted to decibels once.
    ///
    /// Refuses a negative gain rather than turning it into `-inf` dB: a negative
    /// amplitude multiplier is phase inversion, and if a caller wants it, it
    /// should have to say so in decibels where it is visible.
    pub fn linear(gain: f64) -> Result<GainCurve, crate::ExecError> {
        if gain < 0.0 || !gain.is_finite() {
            return Err(crate::ExecError::BadAudioGain { gain });
        }
        Ok(GainCurve::decibels(linear_to_decibels(gain)))
    }

    /// A gain curve whose **keys are decibels**, interpolated in decibels.
    ///
    /// This is the entry point an animated `Filter::Volume` will arrive through,
    /// and it needs no change here when that lands — see the module docs.
    pub fn from_decibels(curve: Curve) -> GainCurve {
        GainCurve {
            property: Property::from_curve(curve),
        }
    }

    /// The linear gain at a frame on the curve's own clock.
    ///
    /// A constant of `-6.0` dB answers `0.501187`, not `-6.0`.
    pub fn at(&mut self, at: Frame) -> f64 {
        decibels_to_linear(self.property.at(at))
    }

    /// The gain in decibels at a frame on the curve's own clock.
    pub fn decibels_at(&mut self, at: Frame) -> f64 {
        self.property.at(at)
    }

    /// Can this gain move?
    pub fn is_constant(&self) -> bool {
        self.property.is_constant()
    }

    /// The curve, in **decibels**, if one survived the constant fold.
    ///
    /// The same units the IR wrote, so an audit reads the plan without a
    /// conversion table next to it.
    pub fn curve(&self) -> Option<&Curve> {
        self.property.curve()
    }

    /// How many times this gain has been asked for a frame before the last one.
    ///
    /// Counted rather than promised for the same reason [`Property::rewinds`]
    /// counts: a forward sweep through a clip must leave this at zero, and any
    /// other number is an evaluation order that a per-sample loop should not
    /// have produced.
    pub fn rewinds(&self) -> u64 {
        self.property.rewinds()
    }

    /// Apply the curve to `samples`, one sample at a time, starting at `at`.
    ///
    /// `at` is the frame the first sample of `samples` lands on, **on the curve's
    /// own clock**. For the default `Timebase::Timeline` that is the timeline
    /// frame, and it is what [`crate::audio::mix::mix`] passes. For a curve
    /// authored on `Timebase::SourceFrame`, [`Curve::to_local`] has already
    /// rewritten the keys into clip-local frames and the caller passes clip-local
    /// 0 — the two are different numbers for the same instant, and which one is
    /// correct is a property of the curve's timebase, not of this function.
    ///
    /// `fps` is the **film's** rate, and it is a required argument rather than a
    /// stored field because the conversion this function performs is the whole
    /// reason it is careful: the loop is over *samples* and the curve is read
    /// over *frames*, and at 24 fps / 48 kHz those differ by a factor of 2000.
    /// An earlier version indexed the curve by sample ordinal, which is a
    /// plausible-looking number that ducks the wrong part of the bed by a factor
    /// of two thousand. Naming the rate at the call site is what makes the
    /// conversion reviewable; hiding it inside the type would make it invisible.
    ///
    /// # NaN cannot enter here
    ///
    /// A duck that reaches exactly 0.0 dB gain multiplies by zero, which is
    /// finite. A duck that reaches a *negative* linear gain — a curve authored
    /// with a key below `0.0` after decibels-to-linear conversion, or a linear
    /// curve with a negative key — is phase inversion, and is applied as written.
    /// What is refused is a non-finite gain, because `0.0 * inf` is the NaN that
    /// `loudnorm` hands the encoder. A key that produces one is a fault in the
    /// IR, and the honest response is to refuse it here rather than to poison
    /// every sample downstream of it.
    pub fn apply(
        &mut self,
        samples: &mut crate::audio::Samples,
        at: Frame,
        fps: film_ir::Fps,
    ) -> Result<(), crate::ExecError> {
        let channels = samples.channels();
        let rate = samples.sample_rate();
        for n in 0..samples.frames() {
            // The frame this sample falls in, on the curve's own clock. Flooring,
            // not rounding — see `frame_of_sample`. A sample 20 ms into frame 0
            // belongs to frame 0.
            let frame = Frame(at.0 + frame_of_sample(n as i64, fps, rate));
            let gain = self.at(frame);
            if !gain.is_finite() {
                return Err(crate::ExecError::NonFiniteAudioGain { at: frame, gain });
            }
            if gain == 1.0 {
                continue;
            }
            let base = n * channels;
            for c in 0..channels {
                samples.data_mut()[base + c] *= gain;
            }
        }
        Ok(())
    }
}
