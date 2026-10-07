//! Compositing modes, opacity, and the weight a transition puts on a layer.
//!
//! # One notion of mixing, borrowed from `colour/`
//!
//! A blend mode answers one question: given the colour already on the canvas
//! (`under`) and the colour arriving (`over`), what colour *is* `over`? That is a
//! per-channel function `B(cb, cs)` and nothing more. The second question — how
//! much of it to keep — belongs to the working space, and it is not re-derived
//! here: every composite in this file ends in [`WorkingSpace::blend`], so the
//! arithmetic that interpolates is the one `colour/space.rs` already pins. A
//! second interpolation written next to it would be a second definition of the
//! same thing, and SPEC §3's claim that the two working spaces differ *only* at
//! the boundaries would no longer be testable.
//!
//! The two are pinned together by `mix` below: at [`BlendMode::Normal`] it is
//! identically `WorkingSpace::mix`, and the test file asserts that rather than
//! assuming it.
//!
//! # A transition consumes time (SPEC C8)
//!
//! The weight spans `[0, 1]` **across the `frames` overlap frames**, so the first
//! overlap frame is a pure outgoing frame and the last is a pure incoming one, and
//! the ramp is uniform: `i / (frames - 1)`. Two consequences worth stating because
//! the alternative is a real, silent defect:
//!
//! * A transition of `d` frames occupies `d` frames of the output. It does not
//!   stack: two 240-frame clips joined by a 24-frame dissolve are **456** frames,
//!   because the clips overlap by exactly 24 and the overlap is counted once.
//! * `d == 1` is one overlap frame, and its only sensible weight is `1`: the
//!   incoming clip. `d == 0` is not a transition at all — it is a cut, and
//!   [`Join::is_cut`] says so rather than dividing by `frames - 1`.
//!
//! The old renderer got the first of these right in one process and wrong the
//! moment it split a film into several, because each pass rendered its own copy
//! of the overlap: a 43-clip film came out 534 frames long, exit code 0, valid
//! file. Nothing here can do that. There is no seam to double-count — the
//! compositor walks absolute timeline frames and each frame is composited once.
//!
//! # The three joins
//!
//! The same `d` frames are simultaneously the *first* `d` frames of the incoming
//! clip and the *last* `d` frames of the outgoing one, which is what E025 means by
//! "the blend region is exactly the transition". So a join is stored on both of
//! its members and each side can answer "how much of me, here" in O(1) with no
//! search and no agreement to be maintained between two indexes.
//!
//! | join | incoming | outgoing | reaches exact zero |
//! |---|---|---|---|
//! | `dissolve` | `w` | `1` | no |
//! | `fade_to_black` | not shown | `1 - w` | yes, on the last overlap frame |
//! | `fade_from_black` | `w` | not shown | yes, on the first overlap frame |
//!
//! The two fades are the two halves of a dip, and each one reaches **absolute**
//! zero rather than "very dark": a fade that bottomed out at 0.4 would look fine
//! and fail the `black_frame` gate, which asks for zero at `pix_th = 0.001`. That
//! is the reason the table attenuates one side to exactly `0` rather than fading
//! both sides toward each other — two sides fading `(1-w)` and `w` sum to 1 and
//! bottom out at their average, which is a cross-dissolve through grey, not a dip
//! through black. The IR carries one transition per boundary and has no way to
//! say "both sides fade", so a full dip costs two joins' worth of a track.
//!
//! A fade composites *over* whatever is beneath, as everything else does. On a
//! single track the picture below is black and the zero is exact; over a live
//! lower track the fade dips toward that track, which is what a dip to black
//! means when there is something underneath to dip to.

use film_ir::Frame;
use film_render::colour::Rgb;
use serde::{Deserialize, Serialize};

use crate::plan::{Layer, Working};
use crate::ExecError;

/// How one layer is laid onto what is already there.
///
/// The whole compositor, in two numbers. A layer with `alpha == 0` contributes
/// nothing at all — not "its own value multiplied by zero", which would still cost
/// a decode and a conversion for a picture nobody sees, and which is why the render
/// loop skips such a layer entirely.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Paint {
    pub mode: BlendMode,
    pub alpha: f32,
}

impl Paint {
    /// The hard-cut case: replace the canvas.
    pub const OPAQUE: Paint = Paint {
        mode: BlendMode::Normal,
        alpha: 1.0,
    };

    /// Contributes nothing.
    pub const NOTHING: Paint = Paint {
        mode: BlendMode::Normal,
        alpha: 0.0,
    };

    pub fn new(mode: BlendMode, alpha: f32) -> Paint {
        Paint { mode, alpha }
    }

    /// True when the layer changes no pixel.
    ///
    /// An exact `== 0.0` and not a tolerance: alpha is produced by
    /// [`Join::weight`], which is a division of small integers, and the one value
    /// that must not be painted is the one a fade reaches deliberately.
    pub fn is_nothing(&self) -> bool {
        self.alpha == 0.0
    }
}

impl Default for Paint {
    fn default() -> Self {
        Paint::OPAQUE
    }
}

/// A separable blend mode: per-channel, backdrop and source.
///
/// **Separable** is the whole of the contract, and it is why
/// [`darker_color`][Self::name] and `lighter_color` are not here: those compare
/// whole colours, so they have no per-channel function and would need a second
/// evaluation path. `film_ir` declares neither, so nothing is lost; if one is ever
/// added it must be marked as non-separable rather than approximated by a channel
/// that happens to look close.
///
/// The formulas are the PDF and CSS compositing definitions, which is also what
/// ffmpeg's `blend` filter implements — the reference here is the published
/// specification rather than either implementation, and the tests state values
/// derived from the definitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlendMode {
    /// `B(cb, cs) = cs`. Also what a dissolve is: a layer arriving at weight `w`.
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
    /// Linear dodge, saturating at one.
    Add,
    /// Linear burn, saturating at zero.
    Subtract,
    Divide,
}

impl BlendMode {
    pub fn name(self) -> &'static str {
        match self {
            BlendMode::Normal => "normal",
            BlendMode::Multiply => "multiply",
            BlendMode::Screen => "screen",
            BlendMode::Overlay => "overlay",
            BlendMode::Darken => "darken",
            BlendMode::Lighten => "lighten",
            BlendMode::ColorDodge => "color_dodge",
            BlendMode::ColorBurn => "color_burn",
            BlendMode::HardLight => "hard_light",
            BlendMode::SoftLight => "soft_light",
            BlendMode::Difference => "difference",
            BlendMode::Exclusion => "exclusion",
            BlendMode::Add => "add",
            BlendMode::Subtract => "subtract",
            BlendMode::Divide => "divide",
        }
    }

    /// The mode's own function, `B(cb, cs)`: what `over` *is*, ignoring weight.
    ///
    /// Arguments are working-space values and are not clamped. An out-of-range
    /// backdrop is a real value (the matrix's error, or a previous `add`), and
    /// hiding it here would hide it everywhere.
    pub fn separable(self, cb: f32, cs: f32) -> f32 {
        match self {
            BlendMode::Normal => cs,
            BlendMode::Multiply => cb * cs,
            BlendMode::Screen => cb + cs - cb * cs,
            // Overlay is hard-light with the operands the other way round: the
            // backdrop decides which branch, not the source.
            BlendMode::Overlay => hard_light(cs, cb),
            BlendMode::Darken => cb.min(cs),
            BlendMode::Lighten => cb.max(cs),
            BlendMode::ColorDodge => {
                if cb == 0.0 {
                    0.0
                } else if cs == 1.0 {
                    1.0
                } else {
                    (cb / (1.0 - cs)).min(1.0)
                }
            }
            BlendMode::ColorBurn => {
                if cb == 1.0 {
                    1.0
                } else if cs == 0.0 {
                    0.0
                } else {
                    1.0 - ((1.0 - cb) / cs).min(1.0)
                }
            }
            BlendMode::HardLight => hard_light(cb, cs),
            BlendMode::SoftLight => soft_light(cb, cs),
            BlendMode::Difference => (cb - cs).abs(),
            BlendMode::Exclusion => cb + cs - 2.0 * cb * cs,
            BlendMode::Add => (cb + cs).min(1.0),
            BlendMode::Subtract => (cb + cs - 1.0).max(0.0),
            // `cs == 0` divides by zero. The specification defines the result as
            // one rather than leaving it to the machine, because "a divide blend
            // by black is white" is a decision somebody has to make and this is
            // where it gets made.
            BlendMode::Divide => {
                if cs == 0.0 {
                    1.0
                } else {
                    (cb / cs).min(1.0)
                }
            }
        }
    }
}

/// `HardLight` of the specification, with the backdrop choosing the branch.
fn hard_light(cb: f32, cs: f32) -> f32 {
    if cs <= 0.5 {
        cb * (2.0 * cs)
    } else {
        screen(cb, 2.0 * cs - 1.0)
    }
}

fn screen(cb: f32, cs: f32) -> f32 {
    cb + cs - cb * cs
}

/// `SoftLight`, which is a curve rather than an identity and is the one mode
/// where a plausible-looking approximation is easy to write.
fn soft_light(cb: f32, cs: f32) -> f32 {
    if cs <= 0.5 {
        cb - (1.0 - 2.0 * cs) * cb * (1.0 - cb)
    } else {
        let d = if cb <= 0.25 {
            ((16.0 * cb - 12.0) * cb + 4.0) * cb
        } else {
            cb.sqrt()
        };
        cb + (2.0 * cs - 1.0) * (d - cb)
    }
}

/// Lay `over` onto `under`, both already in the working space.
///
/// The final step is [`WorkingSpace::blend`] and not a local copy of
/// `under + alpha * (over - under)`, so a blend mode and a dissolve interpolate
/// by one rule. With the backdrop opaque — which it always is, because the canvas
/// starts black and nothing is ever composited under nothing — the specification's
/// four-term compositing formula collapses to exactly this.
pub fn composite(working: Working, under: Rgb, over: Rgb, paint: Paint) -> Rgb {
    if paint.is_nothing() {
        return under;
    }
    let space = working.as_colour();
    let blend = |cb: f32, cs: f32| space.blend(cb, paint.mode.separable(cb, cs), paint.alpha);
    Rgb {
        r: blend(under.r, over.r),
        g: blend(under.g, over.g),
        b: blend(under.b, over.b),
    }
}

/// The same rule for a single **stored** sample, crossing both boundaries.
///
/// This is the shape a caller reaches for when it holds stored values rather than
/// working values — a `dip_to_color` constant, a caption background, a test that
/// wants one number. At [`BlendMode::Normal`] it is identically
/// `WorkingSpace::mix(under, over, alpha)`; that equality is asserted in the test
/// file, because it is the statement that this module adds no second notion of
/// mixing.
pub fn mix(working: Working, under: f32, over: f32, paint: Paint) -> f32 {
    let space = working.as_colour();
    let blended = paint
        .mode
        .separable(space.decode(under), space.decode(over));
    space.encode(space.blend(space.decode(under), blended, paint.alpha))
}

/// Paint a working-space layer onto a canvas, which is also working space.
///
/// Both sides are in the same domain, so nothing is encoded or decoded here. The
/// write boundary is [`crate::Canvas::rgb8`] and it is the only one.
pub fn paint_into(canvas: &mut [f32], layer: &[f32], working: Working, paint: Paint) {
    if paint.is_nothing() {
        return;
    }
    let space = working.as_colour();
    let n = canvas.len().min(layer.len());
    let mut i = 0;
    while i + 2 < n {
        canvas[i] = space.blend(
            canvas[i],
            paint.mode.separable(canvas[i], layer[i]),
            paint.alpha,
        );
        canvas[i + 1] = space.blend(
            canvas[i + 1],
            paint.mode.separable(canvas[i + 1], layer[i + 1]),
            paint.alpha,
        );
        canvas[i + 2] = space.blend(
            canvas[i + 2],
            paint.mode.separable(canvas[i + 2], layer[i + 2]),
            paint.alpha,
        );
        i += 3;
    }
}

// ===========================================================================
// Transitions
// ===========================================================================

/// How two clips meet. A closed enum on purpose.
///
/// `film_ir::Transition` also spells `wipe` and `dip_to_color`, which are in the
/// schema so an agent can propose them and are refused by the validator (E019) and
/// by [`JoinKind::resolve`]. A join that could name them would be a plan that can
/// hold a transition the compositor has no implementation for, and the guard
/// against that has to live in the type as well as in the validator: a plan
/// serialised to JSON and read back is a second input to the compositor, and
/// "unimplemented means error" (SPEC C8's silent-failure class) is only true if
/// the value cannot be spelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JoinKind {
    Dissolve,
    FadeToBlack,
    FadeFromBlack,
}

impl JoinKind {
    /// The IR transition this kernel implements, or an error naming the one that
    /// is declared but not implemented.
    ///
    /// The error is [`ExecError::Unimplemented`] rather than a warning because
    /// silently degrading a wipe to a cut is the defect the SPEC catalogues twice:
    /// the old renderer produced a valid file that was not the film that was asked
    /// for, and nothing said so.
    pub fn resolve(t: &film_ir::Transition) -> Result<Option<JoinKind>, ExecError> {
        match t {
            film_ir::Transition::Cut => Ok(None),
            film_ir::Transition::Dissolve { .. } => Ok(Some(JoinKind::Dissolve)),
            film_ir::Transition::FadeToBlack { .. } => Ok(Some(JoinKind::FadeToBlack)),
            film_ir::Transition::FadeFromBlack { .. } => Ok(Some(JoinKind::FadeFromBlack)),
            other => Err(ExecError::Unimplemented {
                what: "an unimplemented transition",
                phase: "wipe and dip_to_color are not implemented",
                detail: format!(
                    "the IR declares `{other:?}` and the validator rejects it as E019; \
                     film-exec refuses it too rather than rendering it as a cut"
                ),
            }),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            JoinKind::Dissolve => "dissolve",
            JoinKind::FadeToBlack => "fade_to_black",
            JoinKind::FadeFromBlack => "fade_from_black",
        }
    }

    /// How much of each side a join shows at weight `w`.
    ///
    /// Returned `(incoming, outgoing)` so the table above is the whole of the
    /// transition's meaning, and there is no second place where a join decides
    /// anything. [`Paint::NOTHING`] means *not shown*, which is stronger than
    /// "shown at zero": a layer that is not shown is not decoded.
    pub fn sides(self, w: f32) -> (Paint, Paint) {
        match self {
            JoinKind::Dissolve => (Paint::new(BlendMode::Normal, w), Paint::OPAQUE),
            JoinKind::FadeToBlack => (Paint::NOTHING, Paint::new(BlendMode::Normal, 1.0 - w)),
            JoinKind::FadeFromBlack => (Paint::new(BlendMode::Normal, w), Paint::NOTHING),
        }
    }
}

/// A resolved transition: what kind, and which `frames` of the timeline it owns.
///
/// `at` is the first timeline frame of the overlap, which is the incoming clip's
/// first frame and the outgoing clip's `end - frames` frame at the same time. It
/// is stored rather than derived from the layer because both sides of the join
/// store one, and a layer that can answer "am I in a join here" without consulting
/// its partner is what keeps the render loop free of a second opinion about the
/// overlap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Join {
    pub kind: JoinKind,
    pub at: Frame,
    pub frames: Frame,
}

impl Join {
    pub fn new(kind: JoinKind, at: Frame, frames: Frame) -> Join {
        Join { kind, at, frames }
    }

    /// One past the last frame of the overlap.
    pub fn end(&self) -> Option<Frame> {
        self.at.checked_add(self.frames)
    }

    /// A join of no frames is a cut, and is not stored as one.
    pub fn is_cut(&self) -> bool {
        self.frames.0 <= 0
    }

    /// Does this join own timeline frame `at`?
    pub fn covers(&self, at: Frame) -> bool {
        !self.is_cut() && at >= self.at && at < self.end().unwrap_or(self.at)
    }

    /// The join's progress at `at`, from 0 at its first frame to 1 at its last.
    ///
    /// The weight spans `[0, 1]` across the `frames` overlap frames, so
    /// `weight(first) == 0` and `weight(last) == 1` exactly, and consecutive
    /// frames differ by `1 / (frames - 1)` throughout. A definition that used
    /// `i / frames` would never reach either end: the first overlap frame would
    /// already be a blend and the last would still be short of the incoming clip,
    /// so the join would have a visible step at each side of it.
    ///
    /// A one-frame join is the incoming clip: one frame cannot be a ramp, and `0`
    /// would be the outgoing clip, which is a cut the IR did not ask for.
    pub fn weight(&self, at: Frame) -> f32 {
        if self.is_cut() {
            return 1.0;
        }
        let span = self.frames.0 - 1;
        if span <= 0 {
            return 1.0;
        }
        (at.0 - self.at.0) as f32 / span as f32
    }

    /// The weight at `at`, clamped to the join's own interval.
    ///
    /// A frame outside the join has no weight, and `0` is the honest answer rather
    /// than a negative one: the join is not happening here, so nothing of it
    /// applies. Callers that care use [`Join::covers`] first.
    pub fn progress(&self, at: Frame) -> f32 {
        if !self.covers(at) {
            return 0.0;
        }
        self.weight(at)
    }
}

/// Which side of a join a layer is on, at a frame. For a report and for the
/// render loop's own assertion; the pixels do not depend on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Incoming,
    Outgoing,
}

impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Role::Incoming => "incoming",
            Role::Outgoing => "outgoing",
        }
    }
}

/// One layer's whole contribution at one timeline frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Contribution {
    pub paint: Paint,
    /// The join this frame belongs to, and which side of it the layer is on.
    pub role: Option<Role>,
}

/// What one layer contributes at `at` — the whole of the compositor's opacity.
///
/// A layer outside any join paints at its own mode and opacity, which is the hard
/// cut. A layer inside one is one of its two sides and the join decides, except
/// that a side the join does not show stays at zero whatever the layer's own
/// opacity says: re-introducing it at 1% would be a picture nobody asked for.
///
/// Because both sides of a join store the *same* interval, the answer does not
/// depend on which of the two clips comes first in the layer list, and this is
/// O(1) with no search — which is SPEC §6's cost, not a scan for a partner.
pub fn contribution(layer: &Layer, at: Frame) -> Contribution {
    let own = || Contribution {
        paint: Paint::new(layer.blend, layer.opacity),
        role: None,
    };
    if let Some(join) = layer.join_in.as_ref().filter(|j| j.covers(at)) {
        let (incoming, _) = join.kind.sides(join.weight(at));
        return Contribution {
            paint: Paint::new(incoming.mode, layer.opacity * incoming.alpha),
            role: Some(Role::Incoming),
        };
    }
    if let Some(join) = layer.join_out.as_ref().filter(|j| j.covers(at)) {
        let (_, outgoing) = join.kind.sides(join.weight(at));
        return Contribution {
            paint: Paint::new(outgoing.mode, layer.opacity * outgoing.alpha),
            role: Some(Role::Outgoing),
        };
    }
    own()
}

/// [`contribution`]'s answer without the role. The render path's one call.
pub fn paint_at(layer: &Layer, at: Frame) -> Paint {
    contribution(layer, at).paint
}
