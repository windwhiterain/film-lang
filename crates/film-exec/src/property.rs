//! One animated scalar, evaluated per frame through a cursor.
//!
//! Geometry and grading both need the same thing — "what is this property worth
//! at clip-local frame *f*?" — and the old renderer had two answers to it, which
//! is where the pan defect came from. [`Property`] is the single answer, and it
//! is deliberately thin:
//!
//! * **A constant is a constant.** A curve whose keys all carry the same value is
//!   resolved once, here, and never evaluated again — the same rule
//!   [`crate::plan::SpeedSpec`] applies to a rate, and for the same reason: a
//!   caller must be able to tell from a plan that a property cannot move, and
//!   "a stepped curve holding one value" has to be one of the answers.
//!   **The fold is skipped for `b_spline`.** A uniform cubic B-spline over
//!   equal control values returns `v * sum(basis)`, and that sum is one only
//!   mathematically, so folding it would differ from [`Curve::evaluate`] in the
//!   low bits. A spline is therefore always evaluated, which is also the one
//!   place SPEC §6's `O(1)` does not hold.
//! * **Otherwise the value comes from [`CurveCursor`].** `Curve::evaluate` stays
//!   the semantic authority: the cursor walks to the interval `evaluate` would
//!   have selected and recomputes the value with the same expressions, and it
//!   defers to `evaluate` outright for a spline. Nothing here re-derives what a
//!   curve means.
//! * **A backwards frame rewinds.** [`Property::at`] compares against the frame
//!   it last answered and rewinds when the frame moved back, so a cursor cannot
//!   answer a stale interval with a plausible number. The count is readable
//!   through [`Property::rewinds`] and [`TransformTrack`] exposes the sum,
//!   which is what makes "frames only advance" an observation rather than a
//!   promise.

use film_ir::{Curve, Frame, Interp};
use serde::{Deserialize, Serialize};

use crate::ledger::CurveCursor;

/// An animated scalar with its own cursor.
///
/// `Clone` is a deep copy of the curve and a reset of the cursor, so a track can
/// be handed to a frame loop by value and a fresh frame loop starts at the
/// beginning of the walk.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Property {
    /// `None` once a constant curve has been folded away, and for a property
    /// the clip never animated. The two are the same value and stay
    /// distinguishable in a plan only through [`Property::is_constant`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    curve: Option<Curve>,
    /// The value when `curve` is `None`.
    constant: f64,
    /// The interval the walk has reached. Cursor state rather than data, so it
    /// is not part of the plan: a plan read back from JSON starts at the top of
    /// the walk, which is where a fresh render starts anyway.
    #[serde(skip)]
    interval: usize,
    /// The frame [`Property::at`] last answered, for the rewind rule.
    #[serde(skip)]
    last: Option<Frame>,
    /// How many times this property has rewound. Zero for a forward sweep.
    #[serde(skip)]
    rewinds: u64,
}

impl Default for Property {
    /// Zero, because that is what an absent property and an empty curve both
    /// evaluate to.
    fn default() -> Property {
        Property {
            curve: None,
            constant: 0.0,
            interval: 0,
            last: None,
            rewinds: 0,
        }
    }
}

impl Property {
    /// A property that never moves.
    pub fn constant(value: f64) -> Property {
        Property {
            constant: value,
            ..Property::default()
        }
    }

    /// A property that is one — the neutral value of a scale factor, a contrast
    /// and a saturation, and never of a pan.
    pub fn one() -> Property {
        Property::constant(1.0)
    }

    /// Take a curve, folding it to a constant when folding is exact.
    ///
    /// The fold is decided by the *interpolation*, not by the key count: a
    /// one-key curve is a constant under every mode including a spline
    /// (`Curve::evaluate` returns the single key before it reaches the basis),
    /// and a two-key `b_spline` is not.
    pub fn from_curve(curve: Curve) -> Property {
        if foldable(&curve) {
            return Property::constant(curve.keys[0].value);
        }
        Property {
            curve: Some(curve),
            ..Property::default()
        }
    }

    /// The value at a clip-local frame.
    ///
    /// Frames may move in either direction; a frame lower than the last one
    /// rewinds the walk rather than answering from a stale interval.
    pub fn at(&mut self, at: Frame) -> f64 {
        if let Some(last) = self.last {
            if at < last {
                self.rewind();
            }
        }
        self.last = Some(at);
        match &self.curve {
            None => self.constant,
            Some(curve) => {
                let mut cursor = CurveCursor::with_interval(curve, self.interval);
                let value = cursor.at(at);
                self.interval = cursor.interval();
                value
            }
        }
    }

    /// Forget the walk, and say so.
    ///
    /// Counted because a counter nobody reads is a claim nobody can check: over a
    /// forward sweep it must stay at zero, and any other number is a frame loop
    /// that asked a question out of order.
    pub fn rewind(&mut self) {
        self.interval = 0;
        self.last = None;
        self.rewinds += 1;
    }

    /// How many times this property has rewound.
    pub fn rewinds(&self) -> u64 {
        self.rewinds
    }

    /// Can this property move?
    pub fn is_constant(&self) -> bool {
        self.curve.is_none()
    }

    /// The constant, if there is one. A moving property has none.
    pub fn constant_value(&self) -> Option<f64> {
        if self.curve.is_none() {
            Some(self.constant)
        } else {
            None
        }
    }

    /// Whether the property is animated. Reads the curve, not the key count: a
    /// spline over equal keys is animated and is evaluated as one.
    pub fn is_animated(&self) -> bool {
        self.curve.is_some()
    }

    /// The curve, if one survived the fold. A plan report reads this to say
    /// *what* is animated rather than only *that* something is.
    pub fn curve(&self) -> Option<&Curve> {
        self.curve.as_ref()
    }
}

fn foldable(curve: &Curve) -> bool {
    match curve.keys.len() {
        0 => true,
        // `Curve::evaluate` answers a one-key curve from that key, before the
        // interpolation is consulted, so every mode folds to the same value.
        1 => true,
        _ => {
            curve.interp != Interp::BSpline
                && curve
                    .keys
                    .iter()
                    .all(|key| key.value.to_bits() == curve.keys[0].value.to_bits())
        }
    }
}
