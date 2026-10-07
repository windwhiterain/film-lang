//! The numeric kernel: which number each frame gets.
//!
//! Nothing in this module knows ffmpeg exists. Every function here decides a
//! quantity — a dimension, a rounded pixel, a millisecond, a timebase, a stage
//! count, a finish — and some other layer spells that decision as a filter
//! argument. Keeping the decision on this side of that line is what lets the
//! decisions be pinned by tests directly, instead of being read back out of
//! assembled filter prose where one extraction step can quietly shift a rounding
//! mode by half.
//!
//! The exact rounding of each function is load-bearing and is documented on the
//! function, because the three of them that look interchangeable are not:
//! [`canvas`] truncates, [`even_pixel`] rounds away from zero, and
//! [`delay_millis`] rounds half up on integers.

pub use film_ir::Fps;

/// How a frame is put back onto the output canvas.
///
/// One definition, chosen by [`Finish::of_scaled`] and spelled elsewhere. Both
/// lowerings ask the same question of the same four numbers and get the same
/// answer, so they cannot drift: a run whose finish is [`Finish::Crop`] spells
/// the same finish the per-frame path would have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finish {
    /// Aspect-preserving fit, then pad. Also the finish for anything that has
    /// changed the frame's own size — a rotation re-grows the frame, and a fit
    /// placed anywhere but last is undone by it.
    Fit,
    /// The scaled frame overflows the canvas: keep the magnified middle.
    Crop,
    /// The scaled frame is smaller than the canvas: centre it on black.
    Pad,
    /// One axis over, one under. Only the aspect-preserving fit satisfies both,
    /// and it letterboxes on whichever axis is short.
    Aspect,
}

impl Finish {
    /// Which finish a frame of this size needs.
    ///
    /// `sw` x `sh` is the *scaled* size, already rounded by the caller with the
    /// rule the pipeline really produces, so the choice is made from the sizes
    /// that will exist rather than from the arithmetic that is about to make
    /// them. Each arm is safe on its own — the padding form fails outright on a
    /// frame that is too large, which is the failure this function exists to
    /// keep out of the render.
    ///
    /// The interesting arm is the first, and choosing it is what makes a zoom
    /// visible at all. A uniform zoom does not change the aspect ratio, so
    /// refitting its result is the identity and undoes the zoom exactly.
    /// Measured on a bar pattern, 1.0 -> 1.5: refitting put the bars back at
    /// x=80 and x=240, the untransformed positions, leaving only resampling
    /// blur as evidence that anything happened. Keeping the overflow instead
    /// moved them to 140 and 340 — spacing 160 -> 200, exactly 1.25x. So a
    /// push-in crops, and only a pull-back pads: when the frame is smaller than
    /// the canvas there is no picture outside it to reveal, and centring it on
    /// black is the honest result rather than a silent magnification of the
    /// wrong thing.
    pub fn of_scaled(w: u32, h: u32, sw: u32, sh: u32) -> Finish {
        if sw >= w && sh >= h {
            Finish::Crop
        } else if sw <= w && sh <= h {
            Finish::Pad
        } else {
            Finish::Aspect
        }
    }
}

/// The output canvas, as the integers every downstream stage is allowed to name.
///
/// Chroma is carried at half resolution, so every encoder here rejects an odd
/// frame. The dimensions come from the document and are even-ized once, in one
/// place: a span's geometry is then decided at plan time from the IR alone,
/// never from a later stage's own arithmetic, which is what makes two runs of
/// the same film produce the same bytes (SPEC C3).
///
/// Truncates, it does not round: `1921` becomes `1920`, and only ever loses one
/// pixel. Note this is the opposite of [`even_pixel`], which rounds.
pub fn canvas(w: u32, h: u32) -> (u32, u32) {
    ((w & !1).max(2), (h & !1).max(2))
}

/// A crop dimension, even-ized the way 4:2:0 needs it.
///
/// Chroma is carried at half resolution, so an odd crop dimension is rejected
/// downstream. Rounding here rather than letting the encoder refuse the stream
/// keeps the failure at plan time.
///
/// Two steps: round, then even-ize, with a floor of `2` in between. The two
/// properties that are observable and worth stating are both consequences of
/// that order:
///
/// * **No answer is ever `3`.** `3.0` rounds to `3`, is left at `3` by the
///   floor, and the even-ization drops it to `2`. So `2` is the smallest value
///   this can return and `3` is not reachable at all.
/// * **A tie lands on the nearest even number.** `100.5` is `100`, `102.5` is
///   `102`, `3.5` is `4`.
///
/// `round()` is half away from zero, and **that is not observable**: the two
/// integers a tie can produce, `k` and `k + 1`, are consecutive, and even-izing
/// maps both of them onto the same even number whichever one the mode picks.
/// Half-to-even would give an identical result for every input, as would moving
/// the `.max(2)` to after the even-ization. Write down only what the output can
/// distinguish — the tie's final value, and the floor — so the next reader does
/// not spend a review cycle on a difference that cannot surface.
pub fn even_pixel(v: f64) -> u32 {
    ((v.round() as i64).max(2) & !1) as u32
}

/// A frame count as whole milliseconds, rounded half up.
///
/// One sound-side quantity is a wall-clock duration rather than a frame count,
/// so a conversion is unavoidable — and SPEC C1 says it happens on integers.
/// The arithmetic here is `i64` throughout, so the same IR always spells the
/// same number: no `f64` anywhere on the path, and nothing that could round
/// differently on another machine. Rounding rather than truncating matters only
/// off the 24fps grid, where one frame is 41.7ms and truncation would bias the
/// placement half a millisecond early. Either way the result is far under a
/// frame.
///
/// The `num / 2` is an *integer* midpoint. It looks like a lossy stand-in for
/// `0.5 * num` and is not, for either parity of `num`:
///
/// * `num` even — `num / 2` is the exact midpoint, and a genuine tie rounds up.
/// * `num` odd — a tie is not representable at all. `scaled / num == k + 0.5`
///   would mean `scaled == num * k + num / 2`, and the right-hand side is not an
///   integer, so no `scaled` can reach it. The largest remainder that still
///   rounds down is `(num - 1) / 2`, that is `0.5 - 0.5 / num`, and the
///   smallest that rounds up is `(num + 1) / 2` — both exactly where true
///   half-up puts them.
///
/// So this is exact half-up at every rate, odd and even alike, and the odd case
/// cannot drift towards a tie even at a rate of `1001`, where `501` frames
/// lands `0.0005` of a millisecond below the midpoint and rounds to `500`.
/// The tempting "fix" to `(2 * scaled + num) / (2 * num)` is a different
/// expression of the same function and changes nothing; it is not worth making,
/// and it is not worth a test either.
pub fn delay_millis(frames: i64, fps: Fps) -> u64 {
    if frames <= 0 {
        return 0;
    }
    let num = fps.num as i64;
    let den = fps.den as i64;
    // Round half up. See the note on `num / 2` above before touching this.
    let scaled = frames * 1000 * den;
    ((scaled + num / 2) / num).max(0) as u64
}

/// The frame rate as an exact rational timebase, spelled `den/num`.
///
/// **Inverted from the field order on purpose.** A timebase counts ticks *per
/// second*, so 24fps is `1/24` and 23.976 is `1001/24000` — numerator the
/// stored `den`, denominator the stored `num`. Writing `num/den` here would
/// still be a rational and would still be a valid timebase, so nothing about
/// the type system catches the swap; only these strings do.
///
/// Both fields are `u32` and both are printed in full, so this cannot produce a
/// decimal approximation the way a `f64` would. That is the point: settling the
/// clock on an exact frame-aligned rational is what keeps a settled timestamp on
/// a frame boundary, so settling changes the clock a later stage reads and not
/// where any frame lands (SPEC C1).
pub fn frame_timebase(fps: Fps) -> String {
    format!("{}/{}", fps.den, fps.num)
}

/// Stage a rate into legal tempo windows, `0.5` to `2.0` inclusive.
///
/// A tempo factor is only defined over `[0.5, 2.0]`; a rate outside that range
/// is rejected rather than clamped, so a 4x clip needs two stages. The stages
/// multiply to the target and each stays inside the legal window.
///
/// The `1e-9` slack makes both windows closed at their edges: `2.0` and `0.5`
/// are one stage, and so is `2.0 + 1e-10`, while `2.0 + 1e-8` splits. This
/// absorbs the drift of a rate that arrived through a float expression and is
/// nominally exactly on the boundary. The cost is that a rate within `1e-9` of
/// an edge emits a factor just outside the legal window; the alternative would
/// be to split a rate that is exactly on the edge, and a stage count that moves
/// for no visible reason is worse than a factor that is out by a billionth.
///
/// `speed` must be positive. Zero and negatives do not terminate: the halving
/// loop multiplies `remaining` by two forever without moving it off zero.
pub fn atempo_stages(speed: f64) -> Vec<f64> {
    const LIMIT: f64 = 2.0;
    let mut stages: Vec<f64> = Vec::new();
    let mut remaining = speed;
    while remaining > LIMIT + 1e-9 {
        stages.push(LIMIT);
        remaining /= LIMIT;
    }
    while remaining < 1.0 / LIMIT - 1e-9 {
        stages.push(1.0 / LIMIT);
        remaining *= LIMIT;
    }
    stages.push(remaining);
    stages
}
