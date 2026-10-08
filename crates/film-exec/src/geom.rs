//! Geometry: one composition order, one declared pivot, one finish.
//!
//! # The order, and why it is stated rather than inferred
//!
//! ```text
//! crop window  ->  scale  ->  rotate  ->  pan
//! ```
//!
//! All four, in that order, on **every** frame of **every** clip, static or
//! animated, and the position in the IR's `filters` list does not enter into it.
//! A single `Filter::ColorAdjust` therefore always applies last, even when it is
//! written first.
//!
//! The order is not a preference. The old renderer had two of them:
//!
//! * The **static** path put the canvas fit in the picture tail and then
//!   appended the clip's filters, with nothing after them
//!   (`trim,...,fps,scale=..force_original_aspect_ratio,
//!   pad=..` then `,crop=`, `,rotate=`).
//! * The **animated** path always re-fitted at the end of every span
//!   (`fit_to_frame` or `fit_scaled_to_canvas`).
//!
//! Same document, two pictures, depending on which path it took — and the second
//! path's re-fit is the specific thing that made a zoom invisible, because a
//! uniform zoom does not change the aspect ratio, so an aspect-preserving refit of
//! its result is the identity. Measured on a bar pattern at 1.25x, the refit put
//! the bars back at their untransformed positions while keeping the overflow moved
//! them by exactly 1.25x the original spacing. `crate::numeric::Finish`
//! carries the measurement; this module carries the decision.
//!
//! # The transform
//!
//! ```text
//! dest = pivot + R(theta) * (S * (src - pivot)) + pan
//! ```
//!
//! * `src` and `dest` are **point** coordinates, not sample indices: pixel *i*
//!   covers `[i, i + 1)` and its centre is `i + 0.5`. That is the convention
//!   `colour::resample` already uses, and reusing it is what makes a unit scale
//!   the exact identity rather than exactly-nearly it.
//! * `pivot` is **always present in the value**, never defaulted at the point of
//!   use. The plan decides it (the crop window's centre, the picture's centre when
//!   there is no window) and the transform carries it. The old IR had five
//!   independent scalars and no centre, which is precisely why two code paths
//!   could disagree about the same document.
//! * `R(theta)` rotates **counter-clockwise on screen**. `y` points down here, so
//!   a screen counter-clockwise turn is `[[cos, sin], [-sin, cos]]` in these
//!   coordinates. Getting this backwards is a mirror, not a small error, and the
//!   sign is pinned by a test that turns a single corner pixel.
//! * `pan` is in **output pixels** and is applied last, so it translates the
//!   finished picture rather than moving the camera. `+x` is right, `+y` is down.
//! * `S` is per axis. `Motion.scale` is isotropic and sets both; the static
//!   `Filter::Scale { w, h }` names absolute output pixels and so can differ. One
//!   scale type either way, and one code path — the static filter is *not* a
//!   second resampler, it is the same transform with a factor resolved from two
//!   integers.
//!
//! # The finish, and the one thing that must never happen
//!
//! [`Finish`] is reused from `crate::numeric` and answers the same question
//! it always did. What is new is that here it decides **which pixels the layer
//! covers** and nothing else. The scale factor always comes from the curve; it is
//! never re-derived from the destination size. Re-deriving it *is* the refit, and
//! the refit is the identity on a uniform zoom, so a push-in that refits has
//! exactly undone itself while leaving resampling blur as the only evidence that
//! anything happened.
//!
//! * `Crop` — the layer is at least as large as the canvas on both axes. The
//!   overflow is cropped. This is the push-in, and it is the case with a
//!   measurement behind it.
//! * `Pad` — at most as large on both axes. It is centred and the rest of the
//!   canvas is left alone. A pull-back has nothing outside the frame to reveal,
//!   so centring it is the honest result; magnifying it instead would be a
//!   picture nobody asked for.
//! * `Aspect` — one axis over, one under.
//!
//! # Output pixels versus the picture in hand
//!
//! The IR names pan and crop in **output** pixels. A quarter-size contact sheet
//! is the same film frame at a quarter of the pixels (SPEC C13), so those numbers
//! are divided by the view's scale on the way in and the picture moves by the
//! same fraction of itself. A pan of 8 output pixels is a pan of 2 pixels in a
//! quarter-size view, and the picture lands in the same place relative to its own
//! size. `TransformTrack::at` takes the view for exactly this reason, and
//! [`Transform::draw`] therefore needs no view at all: it is handed a picture and
//! a transform already expressed in that picture's pixels.
//!
//! # What is not here
//!
//! * **No second resampler.** Every sample goes through `colour::resample`'s
//!   `bilinear_sample` and `area_sample`, and the choice between them is
//!   `kernel_for`'s, on the ratio the transform actually implies. A magnifier and
//!   a minifier that each computed their own pixel centres would disagree by a
//!   quarter of a pixel at every ratio.
//! * **No working space.** A half-pixel does not move when a transfer function
//!   changes, so anything here that consulted the working space would be wrong
//!   for one of the two settings. Resampling happens on working values either
//!   way, and grading happens after it — see [`crate::grade`].
//! * **No alpha.** [`Placed`] says which pixels a layer covers, and leaves the
//!   arithmetic for putting it there to `crate::blend`. Geometry's contribution is
//!   the answer "these runs of pixels, and not the rest"; it is not a second
//!   opinion about what a layer weighs.

use std::ops::Range;

use film_ir::{Curve, Frame, Timebase};
use serde::{Deserialize, Serialize};

use crate::Scale as ViewScale;
use crate::colour::{BilinearAddress, Kernel, area_sample, bilinear_sample, kernel_for};
use crate::numeric::{self, Finish};
use crate::plan::Rect;
use crate::property::Property;

/// A point in pixel coordinates. Point, not sample: pixel *i* covers
/// `[i, i + 1)` and its centre is `i + 0.5`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub const ZERO: Point = Point { x: 0.0, y: 0.0 };
}

/// A scale factor, per axis.
///
/// Named apart from [`ViewScale`], which is a *rational output scale* — a 1/4
/// contact sheet — where this is a per-axis multiplier on a picture's own size.
/// Two axes rather than one because the static `Filter::Scale { w, h }` names an
/// absolute size and may not preserve the aspect ratio. `Motion.scale` sets both
/// axes to the same value, so the isotropic case needs no separate type and the
/// anisotropic one costs no second code path.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ScaleFactor {
    pub x: f32,
    pub y: f32,
}

impl Default for ScaleFactor {
    /// One on both axes. Anything else is a transform, so this default is the
    /// only one that can be called a default.
    fn default() -> ScaleFactor {
        ScaleFactor { x: 1.0, y: 1.0 }
    }
}

/// The smallest scale that still has an inverse.
///
/// A scale curve is a value from a keyframe file and nothing stops it reading
/// zero or a negative, and `0/negative` has no inverse — the picture would vanish
/// into a divide-by-zero and then into a `NaN` frame that no gate can see. So the
/// floor is applied here, at the one place a scale becomes a mapping, and it is
/// applied with `max` rather than a comparison: `f32::max` returns the non-`NaN`
/// operand, so a `NaN` key lands on the floor as well.
pub const MIN_SCALE: f32 = 1.0e-6;

/// Where a transform scales and rotates about.
///
/// Always carried in the [`Transform`], never defaulted where it is used. The
/// default lives in [`TransformTrack::at`], which is the one place that knows
/// what the clip asked for.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct Pivot {
    pub x: f32,
    pub y: f32,
}

/// One picture transform, fully resolved for one frame.
///
/// A value, not a set of scalars: the composition order has already been applied
/// by the time one of these exists, so nothing downstream can re-order it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Transform {
    /// The source window this transform reads, already clipped to the picture.
    /// Applied first, in **source** pixels, which is what makes a moving window a
    /// frame-accurate reveal: the window selects real source pixels and the scale
    /// then magnifies them.
    pub window: Rect,
    /// The centre of `window`, unless the clip named another.
    pub pivot: Pivot,
    pub scale: ScaleFactor,
    /// Degrees, counter-clockwise on screen.
    pub rotate: f32,
    /// Output pixels, applied last.
    pub pan: Point,
}

impl Default for Transform {
    /// The identity: the whole picture, scaled by one, unrotated, unshifted.
    ///
    /// Written out rather than derived so that a default-constructed transform is
    /// a stated thing and not the result of three defaults agreeing.
    fn default() -> Transform {
        Transform {
            window: Rect {
                x: 0,
                y: 0,
                w: 0,
                h: 0,
            },
            pivot: Pivot::default(),
            scale: ScaleFactor { x: 1.0, y: 1.0 },
            rotate: 0.0,
            pan: Point::ZERO,
        }
    }
}

impl Transform {
    /// The identity for a picture of this size.
    ///
    /// The pivot is the picture's own centre, which is the same rule
    /// [`TransformTrack::at`] applies, so a `Transform` built here and one resolved
    /// from a clip with no geometry agree — and a default that set a zero pivot
    /// would be an "identity" that scales about the origin and moves the picture
    /// by `(1 - s) * centre`.
    pub fn identity(picture: (u32, u32)) -> Transform {
        let window = Rect {
            x: 0,
            y: 0,
            w: picture.0,
            h: picture.1,
        };
        Transform {
            pivot: centre_of(window),
            window,
            ..Transform::default()
        }
    }

    /// Does this transform leave the picture exactly where it was?
    ///
    /// The check is on the *resolved* numbers rather than on which fields are
    /// absent, because a scale of `1.0` written as a two-key curve and a pan of
    /// `0.0` written as a two-key curve are the same transform as no curve at all.
    /// That is the superset relation the project already relies on for speed
    /// curves, applied to geometry: a caller does not have to know how a property
    /// was spelled to know whether it moves.
    ///
    /// Note this is a *predicate*, not a fast path. Nothing in the compositor
    /// skips the draw because of it, and that is deliberate: if identity were a
    /// branch, then "an identity transform returns the input unchanged" would be a
    /// statement about the branch rather than about the sampling, and a sampling
    /// error under a partial transform would be one bug away from being one under
    /// the full one.
    pub fn is_identity(&self, picture: (u32, u32)) -> bool {
        self.scale == ScaleFactor { x: 1.0, y: 1.0 }
            && self.rotate == 0.0
            && self.pan == Point::ZERO
            && self.window
                == (Rect {
                    x: 0,
                    y: 0,
                    w: picture.0,
                    h: picture.1,
                })
    }

    /// Where this transform puts the picture, and how it gets there.
    ///
    /// `None` when the crop window holds nothing of the picture: there is no
    /// placement to report rather than a placement of zero size, because a
    /// zero-sized rectangle is a real rectangle that something else could grow.
    pub fn place(&self, picture: (u32, u32), canvas: (u32, u32)) -> Option<Placement> {
        let source = intersect(
            self.window,
            Rect {
                x: 0,
                y: 0,
                w: picture.0,
                h: picture.1,
            },
        )?;
        if source.w == 0 || source.h == 0 {
            return None;
        }
        let (cos, sin) = trig(self.rotate);
        let (abs_cos, abs_sin) = (cos.abs(), sin.abs());
        let scale = ScaleFactor {
            x: self.scale.x.max(MIN_SCALE),
            y: self.scale.y.max(MIN_SCALE),
        };

        // The transformed picture's own box: the scaled rectangle's bounding box
        // after the rotation. Both halves matter — a scale alone is the first term
        // and a rotation alone is the same formula with the scale at one — and for
        // a rotation this is why an explicit output size is needed at all: keeping
        // the frame the size it was would throw away the corners of the picture
        // rather than show them.
        //
        // `even_pixel` takes the `f64` the rest of the project's rounding
        // decisions take, so the box is computed there rather than by a second
        // rounding rule of its own. An `f32` cosine of 90 degrees is not exactly
        // zero, so this also even-izes `0.0000001 * w` away instead of letting it
        // decide a dimension.
        let scaled_width = source.w as f32 * scale.x;
        let scaled_height = source.h as f32 * scale.y;
        let bbox_width =
            numeric::even_pixel((abs_cos * scaled_width + abs_sin * scaled_height) as f64);
        let bbox_height =
            numeric::even_pixel((abs_sin * scaled_width + abs_cos * scaled_height) as f64);

        // Where the **pivot's image** sits on the canvas: the canvas centre, plus
        // the pan. This is the one fixed point of the transform, and it is
        // continuous so a fractional pan survives into the mapping.
        let centre = Point {
            x: canvas.0 as f32 / 2.0 + self.pan.x,
            y: canvas.1 as f32 / 2.0 + self.pan.y,
        };

        // The box follows the content, and the content follows the pivot. A
        // **named** pivot is an instruction about placement: naming the origin
        // and scaling 2x means the origin holds still and the picture grows away
        // from the canvas centre, so the box has to move off centre with it.
        //
        // The box cannot stay centred in that case. It used to, and that was the
        // second half of the bug: the mapping put a 400-wide picture at
        // `200..1000` while `bbox` reported `-200..600`, and because `region` is
        // derived from the box the draw loop stopped at 600 — a named pivot
        // silently cropped 40% of the picture off the right.
        //
        // For a **rotation** the box is the rotated rectangle and its centre is
        // the content's own centre, so the fixed point is the box centre and the
        // two rules coincide. That is the one case where a rotation is allowed to
        // ignore the pivot, and it is what `numeric::Finish` already encodes.
        //
        // With the default pivot — the content's own centre — the offset below is
        // half the scaled size, so `left` is `centred_offset` and the picture is
        // centred. **Centring is what you get for not saying otherwise, not a
        // rule that overrides what you did say.**
        let (left, top) = if abs_sin == 0.0 && abs_cos == 1.0 {
            (
                (centre.x - self.pivot.x * scale.x).round() as i32,
                (centre.y - self.pivot.y * scale.y).round() as i32,
            )
        } else {
            (
                centred_offset(canvas.0, bbox_width) + self.pan.x.round() as i32,
                centred_offset(canvas.1, bbox_height) + self.pan.y.round() as i32,
            )
        };
        let bbox = Rect {
            x: left,
            y: top,
            w: bbox_width,
            h: bbox_height,
        };

        // Which canvas pixels can this layer touch? The box, clipped to the canvas
        // and grown by one, because a fractional pan moves the mapping by less
        // than a pixel and the per-pixel footprint test — not this rectangle — is
        // what decides coverage. A generous rectangle can only cost a look at a
        // pixel that is then rejected, never produce one that is not there.
        let region = grow(intersect(bbox, canvas_rect(canvas))?, 1);

        // The mapping's anchor: the pivot's image. Computed above from the canvas
        // rather than from the box, because the box is an integer rectangle and a
        // half-pixel pan puts the content between two columns.
        Some(Placement {
            source,
            bbox,
            region,
            finish: Finish::of_scaled(canvas.0, canvas.1, bbox_width, bbox_height),
            kernel_x: kernel_for(source.w, bbox_width),
            kernel_y: kernel_for(source.h, bbox_height),
            pivot: self.pivot,
            scale,
            centre,
            cos,
            sin,
        })
    }

    /// Resample `layer` through this transform into `into`.
    ///
    /// `into` must already be prepared for the canvas size; it is not resized
    /// here, so a frame loop pays for the buffer once. Pixels the transform does
    /// not cover are left **uncovered** rather than filled: a rotation's vacated
    /// corner shows the layer beneath, and a picture panned off the edge does not
    /// leave a black stripe behind it.
    ///
    /// This is the whole-frame draw, and it is one call to [`Draw::rows`] over
    /// every row — the same loop a row band runs, over a different `rows` and a
    /// differently addressed surface. There is no second implementation for a
    /// worker to run, which is the mechanism behind a parallel frame being a set
    /// of disjoint sequential frames rather than a decomposition of one.
    pub fn draw(&self, into: &mut Placed, layer: &[f32], picture: (u32, u32)) -> Drawn {
        let Some(draw) = self.resolve(picture, into.view) else {
            // Nothing lands on this canvas, so the surface must not be left
            // claiming a previous layer's coverage: `Drawn::empty` reports zero
            // covered and `covered` has to agree with it.
            into.clear();
            return Drawn::empty();
        };
        into.prepare_planes(picture);
        into.transpose_rows(layer, picture);
        let height = into.height;
        let mut surface = into
            .surface_bands(std::slice::from_ref(&(0..height)))
            .pop()
            .expect("one row range is one band");
        let covered = draw.rows(&mut surface, &(0..height));
        draw.drawn(covered)
    }

    /// Resolve this transform once for a canvas, so a frame's rows can be drawn
    /// on several workers without each of them re-deriving the same placement.
    ///
    /// `None` when the crop window holds nothing of the picture, which is
    /// [`Transform::place`]'s answer for the same reason: there is no placement
    /// to report rather than a placement of zero size.
    pub fn resolve(&self, picture: (u32, u32), canvas: (u32, u32)) -> Option<Draw> {
        self.place(picture, canvas).map(|placement| {
            let sampler = Sampler::new(&placement, picture);
            Draw { placement, sampler }
        })
    }
}

/// One frame's draw, resolved and ready to be split by row.
///
/// The placement and the sampler are derived once per frame rather than once per
/// band: both are a function of the transform and the canvas alone, so deriving
/// them per band would compute the same two numbers on every core.
#[derive(Debug, Clone, Copy)]
pub struct Draw {
    placement: Placement,
    sampler: Sampler,
}

impl Draw {
    /// This draw's `region`, `bbox` and `finish`, with `covered` supplied.
    ///
    /// The covered count is a parameter because it is the one thing about a draw
    /// that belongs to no single band: it is the sum over the bands, and the sum
    /// is over integers.
    pub fn drawn(&self, covered: u64) -> Drawn {
        Drawn {
            region: self.placement.region,
            bbox: self.placement.bbox,
            finish: self.placement.finish,
            covered,
        }
    }

    /// The canvas rows `rows` of `surface`, and how many of their pixels this
    /// layer covers.
    ///
    /// `surface` holds the rows `rows` and nothing else, so `at` is band-local
    /// and a band never names a pixel outside itself. For `rows` spanning the
    /// whole canvas that is the addressing the single-threaded path has always
    /// used, byte for byte.
    ///
    /// **The only implementation of the per-pixel draw.** A whole frame, a band
    /// and a one-row band are this loop over a different `rows`.
    pub fn rows(&self, surface: &mut Surface<'_>, rows: &Range<u32>) -> u64 {
        // Every draw starts by forgetting the last one's coverage: a stale
        // `true` would composite a picture that is not there.
        surface.covered.fill(false);
        let placement = &self.placement;
        // One per draw, not one per pixel: the footprint is read from the
        // placement's rotation and scale and from nothing else, so recomputing
        // it inside the loop recomputed the same two numbers a third of a
        // million times. `Sampler::new` already holds this pair.
        let (half_x, half_y) = (self.sampler.half_x, self.sampler.half_y);
        let mut covered = 0u64;
        let mut pixel = [0.0f32; 3];

        // The region can hang off the canvas, so the bounds are computed in `i64`
        // and clamped rather than added in `i32`: a pan of a very large number
        // would overflow the addition and wrap the loop round the whole canvas.
        // The top and the bottom are then narrowed to this band's rows, which is
        // the whole of what being a band means.
        let left = placement.region.x.max(0) as u32;
        let top = placement.region.y.max(0) as u32;
        let right = (placement.region.x as i64 + placement.region.w as i64)
            .min(surface.view.0 as i64)
            .max(0) as u32;
        let bottom = ((placement.region.y as i64 + placement.region.h as i64)
            .min(surface.view.1 as i64)
            .max(0) as u32)
            .min(rows.end);
        for y in top.max(rows.start)..bottom {
            for x in left..right {
                let (x, y) = (x as f32, y as f32);
                let (sx, sy) = placement.preimage(x + 0.5, y + 0.5);
                if !placement.touches_source(sx, sy, half_x, half_y) {
                    continue;
                }
                // Index space, which is what both kernels take.
                let (ix, iy) = (sx - 0.5, sy - 0.5);
                let at = surface.width as usize * (y as usize - rows.start as usize) + x as usize;
                self.sampler.sample_rgb(surface.planes, ix, iy, &mut pixel);
                surface.rgb[at * 3..at * 3 + 3].copy_from_slice(&pixel);
                surface.covered[at] = true;
                covered += 1;
            }
        }
        covered
    }
}

/// The resolved geometry of one frame: a box, a region, a kernel per axis, and
/// the mapping from canvas points back to source points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    /// The source window, clipped to the picture.
    pub source: Rect,
    /// The transformed picture's box on the canvas, before coverage. For a
    /// rotation this is the **output size**, and it is why a rotation grows the
    /// frame instead of cropping itself.
    pub bbox: Rect,
    /// The canvas pixels worth examining.
    pub region: Rect,
    /// How the layer meets the canvas: cropped, centred, or letterboxed.
    pub finish: Finish,
    pub kernel_x: Kernel,
    pub kernel_y: Kernel,
    pub pivot: Pivot,
    pub scale: ScaleFactor,
    /// Where the content's centre sits on the canvas, in **continuous** canvas
    /// coordinates.
    ///
    /// Not `bbox`'s centre: the box is a pixel rectangle, so it carries a
    /// rounded pan, and anchoring on it would quantise every pan to whole output
    /// pixels. A pan of half a pixel has to move the picture half a pixel —
    /// sub-pixel drift is most of what makes a move look smooth. This is the box's
    /// centre plus the fraction `place` dropped when it rounded.
    centre: Point,
    cos: f32,
    sin: f32,
}

impl Placement {
    /// The source point under a canvas point.
    ///
    /// The inverse of `centre + R(theta) * (S * (p - pivot))`, where `centre` is
    /// the **centre of [`Placement::bbox`]** — the box the placement already
    /// computed, centred on the canvas and carrying the pan.
    ///
    /// **The anchor is the box's centre, not the pivot's own coordinates.** That
    /// is the whole of the fix, and it is what makes `bbox` and the coverage mask
    /// describe the same rectangle: the pivot's *image* lands at the box's centre,
    /// so wherever the box says the content is, the mapping agrees.
    ///
    /// The earlier version subtracted `pivot + pan` instead, which treated the
    /// pivot's **source** coordinate as its canvas coordinate. The two models
    /// differ by `(1 - s) * pivot`, which is **zero when the scale is one and the
    /// picture is the canvas's size** — so nearly every geometry fixture in the
    /// tree could not see the disagreement. Measured for a 4x2 picture on an 8x4
    /// canvas at scale 1.0, the old mapping painted rows 0..1 columns 1..3: the
    /// picture sat in the top-left corner, displaced by `(-1, -1)` from the box
    /// that reported it, with its right column then clipped by a region computed
    /// from the correct box.
    ///
    /// `numeric::Finish` already says a frame smaller than the canvas is centred,
    /// which is this model and not the other one. The rotation agrees with it
    /// rather than conflicting: for a rotation `bbox` is the output size, itself
    /// centred, so a rotated layer turns about the canvas centre — the same answer
    /// a centred layer gives when the scale is one.
    ///
    /// Deriving the anchor from the box also stops the pan being counted twice.
    /// `place` already folds `pan` into the box's position (rounded, because the
    /// box is an integer rectangle), so subtracting `placement.pan` again here was
    /// applying the whole pan a second time against a box that had already moved.
    pub fn preimage(&self, x: f32, y: f32) -> (f32, f32) {
        let dx = x - self.centre.x;
        let dy = y - self.centre.y;
        (
            self.pivot.x + (self.cos * dx - self.sin * dy) / self.scale.x,
            self.pivot.y + (self.sin * dx + self.cos * dy) / self.scale.y,
        )
    }

    /// Half the source footprint of one canvas pixel, per axis.
    ///
    /// The forward map of a canvas pixel is a parallelogram with edges
    /// `R(-theta) * (1/scale.x, 0)` and `R(-theta) * (0, 1/scale.y)`; its bounding
    /// box on the source axes is what this returns. For an unrotated transform
    /// that is exactly `0.5 / scale`, which is the whole footprint and not an
    /// approximation of it — the approximation only appears when a rotation makes
    /// the footprint wider than a box, and a separable sampler has no way to take
    /// a rotated box anyway. The alternative, bilinear everywhere, is not "more
    /// exact": it is a kernel that ignores how much source a destination pixel
    /// covers, which is aliasing, and aliasing on a downscale is the difference
    /// between a smooth preview and a shimmering one.
    pub fn footprint(&self) -> (f32, f32) {
        let (abs_cos, abs_sin) = (self.cos.abs(), self.sin.abs());
        (
            (abs_cos / self.scale.x + abs_sin / self.scale.y) * 0.5,
            (abs_sin / self.scale.x + abs_cos / self.scale.y) * 0.5,
        )
    }

    /// Does this canvas pixel's footprint meet the picture with any area at all?
    ///
    /// The one edge decision geometry makes, and the comparisons are **strict**:
    /// a footprint that touches the picture's boundary at a single point shares no
    /// area with it, and counting it would grow every rotated layer by a ring of
    /// pixels that are half-covered at best. A pixel that overlaps with *area* is
    /// still covered, and the kernels hold the edge value there — a clamp that is
    /// off by one pixel is a visible border. A pixel that misses entirely is left
    /// uncovered, which is the rotation's vacated corner and the honest answer:
    /// the layer is not there, so it must not paint over what is.
    pub fn touches_source(&self, sx: f32, sy: f32, half_x: f32, half_y: f32) -> bool {
        let low_x = self.source.x as f32;
        let low_y = self.source.y as f32;
        let high_x = low_x + self.source.w as f32;
        let high_y = low_y + self.source.h as f32;
        sx + half_x > low_x && sx - half_x < high_x && sy + half_y > low_y && sy - half_y < high_y
    }
}

/// What one draw call wrote.
///
/// # The two rectangles, and what each is authoritative about
///
/// `bbox` and the `covered` mask describe the same rectangle whenever the scale
/// leaves the content's size even, and the mapping is anchored on the box's
/// centre so that is the normal case. They are **not** interchangeable in
/// general, for two reasons that are both structural rather than accidental:
///
/// 1. `bbox` is **even-ized**. A content of 6x3 reports a box of 6x2, so no mask
///    anchored on it can be the size of a 6x3 content. `numeric::even_pixel`
///    exists because an output size has to be even, not because the content is.
/// 2. `bbox` is **integral**. A pan of half a pixel puts the content between two
///    pixel columns, and no integer rectangle can be where it is. The mapping
///    carries the fraction; the box cannot.
///
/// So: the pixels this draw wrote are the `covered` mask, `covered` counts them,
/// and [`Placed::is_fully_covered`] reads the mask — that is always the truth
/// about *coverage*. `bbox` is a **placement** report: where the layer is
/// intended to sit, quantised to whole pixels. A caller reasoning about coverage
/// must use `covered`; a caller reasoning about where the layer is *going* is
/// reading `bbox`, and must not expect a fractional answer from it.
///
/// `region` is the one rectangle that is authoritative about *itself*: it is the
/// loop bound, grown by one pixel so a fractional pan cannot fall outside it, and
/// it is never smaller than the pixels the draw wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Drawn {
    /// The canvas pixels examined.
    pub region: Rect,
    /// The transformed picture's box.
    pub bbox: Rect,
    /// How the layer met the canvas.
    pub finish: Finish,
    /// How many pixels were actually written. Less than the region's area means
    /// there are holes, and for a rotation that is the point rather than a defect.
    pub covered: u64,
}

impl Drawn {
    /// Nothing landed: no region, no box, and no covered pixels.
    pub fn empty() -> Drawn {
        Drawn {
            region: Rect {
                x: 0,
                y: 0,
                w: 0,
                h: 0,
            },
            bbox: Rect {
                x: 0,
                y: 0,
                w: 0,
                h: 0,
            },
            finish: Finish::Pad,
            covered: 0,
        }
    }
}

/// A resampled layer sitting on the canvas, with the pixels it covers.
///
/// The buffer is reusable frame to frame, which is what keeps a per-frame
/// geometry from becoming a per-frame allocation. Coverage is **binary** because a
/// hard geometric edge is the only thing that produces it: a destination pixel is
/// either inside the transformed picture's footprint or it is not, and the
/// sampling clamps at the boundary rather than fading, so there is no partial
/// coverage to store. Alpha that comes from somewhere else — a layer's opacity, a
/// transition's weight — belongs to `crate::blend`, which multiplies it in after.
#[derive(Debug, Clone, PartialEq)]
pub struct Placed {
    /// Working-space RGB, interleaved, canvas-sized. Meaningful only where
    /// [`Placed::covered`] is true.
    pub rgb: Vec<f32>,
    /// Which canvas pixels this layer covers.
    pub covered: Vec<bool>,
    /// The three channels as planes, reused between frames.
    ///
    /// The kernels take a `&[f32]` of one channel, and a strided twin of them
    /// would be a second sampler free to disagree with the first about where a
    /// pixel centre is. Holding the planes here rather than building them per draw
    /// is the difference between one sampler and a per-frame allocation of three
    /// canvas-sized buffers — the same trade `resample_plane` makes when it
    /// transposes to get a row per column, taken once instead of per frame.
    planes: [Vec<f32>; 3],
    view: (u32, u32),
    width: u32,
    height: u32,
}

impl Placed {
    /// A buffer for a canvas, ready to draw into.
    pub fn new(view: (u32, u32)) -> Placed {
        let mut placed = Placed {
            rgb: Vec::new(),
            covered: Vec::new(),
            planes: [Vec::new(), Vec::new(), Vec::new()],
            view: (0, 0),
            width: 0,
            height: 0,
        };
        placed.prepare(view);
        placed
    }

    /// Size the buffer for a canvas and clear it.
    ///
    /// Clearing is not politeness: a stale `true` in [`Placed::covered`] would
    /// composite a picture that is not there, and a stale sample would be a frame
    /// that looks almost right.
    pub fn prepare(&mut self, view: (u32, u32)) {
        let pixels = view.0 as usize * view.1 as usize;
        self.rgb.clear();
        self.rgb.resize(pixels * 3, 0.0);
        self.covered.clear();
        self.covered.resize(pixels, false);
        for plane in &mut self.planes {
            plane.clear();
        }
        self.view = view;
        self.width = view.0;
        self.height = view.1;
    }

    /// Make the planes the size of `picture`, so a worker can write its own rows
    /// of them without any of them resizing underneath another worker.
    ///
    /// A length check and no allocation in the ordinary case. Called by the
    /// caller rather than from inside the band loop for exactly that reason: the
    /// resize is not a per-row decision and must not be taken concurrently.
    pub fn prepare_planes(&mut self, picture: (u32, u32)) {
        let pixels = picture.0 as usize * picture.1 as usize;
        for plane in &mut self.planes {
            if plane.len() != pixels {
                plane.clear();
                plane.resize(pixels, 0.0);
            }
        }
    }

    /// Split an interleaved layer into the three planes, in place, for the whole
    /// picture.
    pub(crate) fn transpose_rows(&mut self, layer: &[f32], picture: (u32, u32)) {
        let pixels = picture.0 as usize * picture.1 as usize;
        let [red, green, blue] = &mut self.planes;
        transpose_rows(layer, [&mut red[..], &mut green[..], &mut blue[..]], pixels);
    }

    /// The three planes cut into one band per row range of the **picture**, in
    /// the same order as `rows`.
    ///
    /// Every band of every plane is a different region of memory, so two workers
    /// transposing two bands cannot collide — which is the property that lets the
    /// transpose run in parallel at all.
    pub(crate) fn plane_bands(
        &mut self,
        rows: &[Range<u32>],
        picture_width: u32,
    ) -> Vec<[&mut [f32]; 3]> {
        let [red, green, blue] = &mut self.planes;
        let r = crate::parallel::split_rows(&mut red[..], rows, picture_width);
        let g = crate::parallel::split_rows(&mut green[..], rows, picture_width);
        let b = crate::parallel::split_rows(&mut blue[..], rows, picture_width);
        r.into_iter()
            .zip(g)
            .zip(b)
            .map(|((r, g), b)| [r, g, b])
            .collect()
    }

    /// The canvas surface cut into one [`Surface`] per row range, in the same
    /// order as `rows`.
    pub(crate) fn surface_bands(&mut self, rows: &[Range<u32>]) -> Vec<Surface<'_>> {
        let width = self.width;
        let view = self.view;
        let planes = &self.planes;
        let mut rgb_rest: &mut [f32] = &mut self.rgb;
        let mut covered_rest: &mut [bool] = &mut self.covered;
        let mut out = Vec::with_capacity(rows.len());
        for range in rows {
            // The surface is interleaved RGB and one flag a pixel, so the two
            // slices a band holds are three times and one times a row. Every
            // other split in this crate differs by that same factor and nothing
            // else, and getting it wrong is a stride bug rather than a wrong
            // answer — it walks off the end of the band.
            let pixels = range.len() * width as usize;
            let (rgb, tail) = rgb_rest.split_at_mut(pixels * 3);
            let (covered, tail_covered) = covered_rest.split_at_mut(pixels);
            out.push(Surface {
                rgb,
                covered,
                planes,
                view,
                width,
            });
            rgb_rest = tail;
            covered_rest = tail_covered;
        }
        out
    }

    /// Forget every cover, leaving the samples for the next draw to overwrite.
    fn clear(&mut self) {
        self.covered.fill(false);
    }

    /// The canvas size this buffer was prepared for.
    pub fn view(&self) -> (u32, u32) {
        self.view
    }

    /// Does this layer cover every pixel?
    ///
    /// The common case, and the one that lets a caller make a single call instead
    /// of one per row.
    pub fn is_fully_covered(&self) -> bool {
        self.covered.iter().all(|c| *c)
    }

    /// The covered pixels of one row, as a run.
    ///
    /// A run rather than a list of pixels because a run is what a caller can hand
    /// to a slice-based compositor without copying, and because the shape of the
    /// answer is itself worth pinning: a rotation's covered region in a row is
    /// contiguous, and a caller that assumed otherwise would be wrong about the
    /// corners.
    pub fn run(&self, y: u32) -> Option<Run> {
        let width = self.width as usize;
        let row = &self.covered[y as usize * width..(y as usize + 1) * width];
        run_of(row, y)
    }

    /// Every covered row's run, in ascending `y`.
    pub fn runs(&self) -> impl Iterator<Item = Run> + '_ {
        (0..self.height).filter_map(move |y| self.run(y))
    }
}

/// The first and last covered column of one row, and nothing else.
///
/// **One definition, two callers.** A whole canvas asks about row `y`; a row band
/// asks about its own `y` minus where the band starts. The shape of the answer —
/// first covered column, last covered column, and the gap between them being
/// covered — is the same question either way, and a second scan written beside
/// this one would be a second opinion about where a rotation's edge is.
fn run_of(row: &[bool], y: u32) -> Option<Run> {
    let first = row.iter().position(|c| *c)? as u32;
    let last = row.iter().rposition(|c| *c)? as u32;
    Some(Run {
        y,
        x: first,
        pixels: last - first + 1,
    })
}

/// One band of rows of a [`Placed`] surface: where a worker writes, and the
/// picture it reads.
///
/// **The asymmetry is the design.** `rgb` and `covered` are this band's rows and
/// nothing else, so an index into them is band-local and no two bands can name
/// the same element. The planes are the **whole** picture and are shared, because
/// a canvas row's samples land anywhere in the picture: a zoomed band's first row
/// reads the source rows that belong to every other band. The picture is read, the
/// canvas is written, and only one of the two can be split — which is why a band is
/// not a private frame and why the memory a band costs is a slice, not a copy.
pub struct Surface<'a> {
    /// Working-space RGB, interleaved, for this band's rows.
    pub rgb: &'a mut [f32],
    /// Which of this band's canvas pixels the layer covers.
    pub covered: &'a mut [bool],
    /// The three channels of the whole picture, read-only.
    pub planes: &'a [Vec<f32>; 3],
    /// The canvas as a whole — the region clamps against this, not against the
    /// band, or a band at the edge would clamp against its own width.
    pub view: (u32, u32),
    /// A row's worth of the two slices above.
    pub width: u32,
}

impl Surface<'_> {
    /// Does this band cover every one of its pixels?
    ///
    /// Decided per band rather than per canvas, and the pixels are the same
    /// either way: a band that covers all of its rows has every one of those
    /// rows' runs spanning the full width, so compositing it as one slice and
    /// compositing it run by run write the same values in the same order. A
    /// canvas that is fully covered in one band and not in another takes the run
    /// path for the band that has a hole and the whole-band path for the one that
    /// does not, and lands on the same frame as the single decision would.
    pub fn fully_covered(&self) -> bool {
        self.covered.iter().all(|c| *c)
    }

    /// This band's covered rows, as runs **relative to the band**, so a
    /// `Run::offset` here indexes `rgb` and the caller's canvas band alike.
    pub fn runs(&self, rows: Range<u32>) -> impl Iterator<Item = Run> + '_ {
        let width = self.width as usize;
        let start = rows.start;
        rows.filter_map(move |y| {
            let at = (y as usize - start as usize) * width;
            run_of(&self.covered[at..at + width], y - start)
        })
    }
}

/// Interleaved working RGB into three planes, for the `pixels` in hand.
///
/// Both sides are the same band: `layer` holds the band's interleaved triples and
/// each plane holds the band's samples, so the index into one is the index into
/// the others. A whole picture is the same call with `pixels` set to all of them,
/// which is why there is one implementation rather than a whole-picture one beside
/// a banded one.
pub(crate) fn transpose_rows(layer: &[f32], planes: [&mut [f32]; 3], pixels: usize) {
    for (index, triple) in layer.chunks_exact(3).take(pixels).enumerate() {
        planes[0][index] = triple[0];
        planes[1][index] = triple[1];
        planes[2][index] = triple[2];
    }
}

/// A contiguous run of covered pixels in one row of the canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    pub y: u32,
    pub x: u32,
    /// How many pixels, counting `x` as the first.
    pub pixels: u32,
}

impl Run {
    /// The first triple of this run in a canvas-sized interleaved buffer.
    pub fn offset(&self, width: u32) -> usize {
        ((self.y as usize * width as usize) + self.x as usize) * 3
    }

    /// How many `f32` the run covers: three per pixel.
    ///
    /// A run is never empty — it is the first and last covered column of a row
    /// that has one — so there is no length-zero case to ask about, which is why
    /// this is not a bare `len` with an `is_empty` beside it.
    pub fn floats(&self) -> usize {
        self.pixels as usize * 3
    }
}

// ===========================================================================
// The track: curves in, one transform out
// ===========================================================================

/// Every animated property of one clip, and the cursor that walks them.
///
/// A cursor, not a value, because a clip's geometry is asked for once per frame
/// and a curve scanned per frame is `O(frames * keys)` (SPEC §6). The interval
/// walk is [`crate::ledger::CurveCursor`]'s, which is the one `Curve::evaluate`
/// would have taken, so this cannot drift from the semantic authority — and which
/// defers to `Curve::evaluate` for a spline, the one place SPEC §6's `O(1)` does
/// not hold and does not pretend to.
///
/// A clip's length is nowhere in this type. A property that moves and a property
/// that does not are asked the same question the same number of times, which is
/// the property the old renderer could not offer: there, a filter that appeared
/// and disappeared mid-clip forced a cut, so a monotone zoom cost two chains
/// whatever its length. Here there is no filter set to freeze.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransformTrack {
    /// Pan, in output pixels, before the view scale is divided out.
    pub pan_x: Property,
    pub pan_y: Property,
    /// Scale, per axis. Equal unless the clip named an absolute size.
    pub scale_x: Property,
    pub scale_y: Property,
    /// Degrees, counter-clockwise on screen.
    pub rotate: Property,
    /// The crop window, in output pixels. `None` is the whole picture.
    pub window: Option<WindowTrack>,
    /// Whether `scale_x` / `scale_y` are multipliers or absolute sizes.
    pub scale_meaning: ScaleMeaning,
    /// Which part of the window a scale and a rotation happen about, as a
    /// fraction of the window's own size. `None` is the window's centre.
    ///
    /// A **fraction of the window** rather than a point, and that is the whole
    /// design: a pivot says *which part of the picture* the move is about, and
    /// the same film at a quarter size (SPEC C13's contact sheet) must move about
    /// the same part. A pivot in pixels would be a quarter of itself there.
    ///
    /// It is a `film_ir` type, not a [`Pivot`] of this module, because it has not
    /// been resolved yet - resolving it needs the window, and the window is a
    /// per-frame value. One definition of "normalised to the window" therefore
    /// lives in [`TransformTrack::at`], and the two are not interchangeable.
    pub pivot: Option<film_ir::Pivot>,
}

/// Whether a scale property is a factor or an absolute size in output pixels.
///
/// A property of the *clip*, not of the frame, because the validator refuses a
/// clip carrying both an animated motion and the static transform filters
/// (E032) — so no clip can mean both things at once. It matters because an
/// absolute size has to be divided by the picture in hand, and a quarter-size
/// view hands over a quarter-size picture: resolving the factor at plan time from
/// the full-size canvas would make a preview four times too big, which is SPEC
/// C13 failing in the most invisible way there is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ScaleMeaning {
    /// A multiplier. `1.0` is unscaled.
    #[default]
    Factor,
    /// A size in output pixels, resolved against the picture in hand.
    Absolute,
}

/// The crop window's four edges, each its own curve.
///
/// A window rather than a pair of corners because the IR's `CropCurve` has `w` and
/// `h` and *optional* `x` and `y`, and `x`/`y` default to zero. The width and
/// height go through `numeric::even_pixel` for the reason that function exists:
/// the encoded output is 4:2:0 and an odd crop dimension is refused there, so it
/// is decided here instead of downstream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowTrack {
    pub x: Property,
    pub y: Property,
    pub w: Property,
    pub h: Property,
}

impl Default for WindowTrack {
    fn default() -> WindowTrack {
        WindowTrack {
            x: Property::constant(0.0),
            y: Property::constant(0.0),
            w: Property::one(),
            h: Property::one(),
        }
    }
}

impl WindowTrack {
    /// The window at a clip-local frame, in the picture's own pixels.
    ///
    /// `x` and `y` are **not** clamped to zero. The old renderer clamped them,
    /// and that silently shows the wrong part of the source: a window at `x = -40`
    /// clamped to `0` reveals forty pixels that were not asked for. Here the
    /// window keeps its value and is intersected with the picture, so a window
    /// that hangs off the edge reveals what is actually inside it and a window
    /// that is entirely outside reveals nothing at all — both visible, where a
    /// clamp is neither.
    pub fn at(&mut self, local: Frame, view: ViewScale) -> Rect {
        // Picture pixels per output pixel. `Scale { num, den }` is `num/den` of
        // the full size — the same arithmetic `Scale::size` does — so a quarter
        // size is a quarter of a picture pixel for every output pixel.
        let to_picture = |output_pixels: f64| output_pixels * view.num as f64 / view.den as f64;
        Rect {
            x: to_picture(self.x.at(local)).round() as i32,
            y: to_picture(self.y.at(local)).round() as i32,
            w: numeric::even_pixel(to_picture(self.w.at(local))),
            h: numeric::even_pixel(to_picture(self.h.at(local))),
        }
    }
}

impl TransformTrack {
    /// A track that does nothing: the whole picture, unscaled, unrotated, unshifted.
    pub fn identity() -> TransformTrack {
        TransformTrack {
            pan_x: Property::constant(0.0),
            pan_y: Property::constant(0.0),
            scale_x: Property::one(),
            scale_y: Property::one(),
            rotate: Property::constant(0.0),
            window: None,
            scale_meaning: ScaleMeaning::Factor,
            pivot: None,
        }
    }

    /// Resolve a clip's geometry, onto the clip-local clock.
    ///
    /// The whole of the IR's geometry surface, and it is a small one on purpose:
    /// `crop`, `scale`, `rotate` and `motion` are alternatives or a stack, and
    /// the validator refuses a clip carrying both an animated `motion` and any of
    /// the static three (E032) because the order they would compose in would be a
    /// guess rather than a decision. Everything that survives that lands in the
    /// same four properties here, in the same order, so a static filter and a
    /// one-key curve are the same transform rather than two kinds of it.
    ///
    /// The clip's named `pivot` is read here too, and it is the one piece that is
    /// not a filter. It stays a fraction of the window rather than a resolved
    /// point, because the window is a per-frame value and resolving it at plan
    /// time would pin a crop animation's pivot to its first frame.
    ///
    /// Two repetitions of the same static filter take the last one. That is
    /// document order, which is at least *a* rule; refusing a film over a case the
    /// validator does not think worth a code would be worse.
    pub fn from_clip(clip: &film_ir::Clip) -> TransformTrack {
        use film_ir::Filter;
        let mut track = TransformTrack::identity();
        // Read before the filters, and not from one: the pivot is a clip field,
        // not a filter, so there is nothing to iterate and no "last one wins" to
        // decide. A pivot of exactly (0.5, 0.5) is kept as stated rather than
        // folded into `None`, because the document said it and a plan that
        // reports what the document said is worth more than a byte saved.
        track.pivot = clip.pivot;
        for filter in &clip.filters {
            match filter {
                Filter::Crop { w, h, x, y } => {
                    track.window = Some(WindowTrack {
                        x: Property::constant(*x as f64),
                        y: Property::constant(*y as f64),
                        w: Property::constant(*w as f64),
                        h: Property::constant(*h as f64),
                    });
                }
                Filter::Scale { w, h } => {
                    track.scale_x = Property::constant(*w as f64);
                    track.scale_y = Property::constant(*h as f64);
                    track.scale_meaning = ScaleMeaning::Absolute;
                }
                Filter::Rotate { degrees } => {
                    track.rotate = Property::constant(*degrees);
                }
                Filter::Motion(motion) => {
                    let property =
                        |curve: &Curve| Property::from_curve(local(curve, clip.src_in, clip.at));
                    if let Some(curve) = &motion.x {
                        track.pan_x = property(curve);
                    }
                    if let Some(curve) = &motion.y {
                        track.pan_y = property(curve);
                    }
                    if let Some(curve) = &motion.scale {
                        // One curve, two axes. The IR's animated scale is
                        // isotropic, so the two axes are the same number; cloning
                        // is cheaper than a second representation of "isotropic".
                        track.scale_x = property(curve);
                        track.scale_y = track.scale_x.clone();
                    }
                    if let Some(curve) = &motion.rotate {
                        track.rotate = property(curve);
                    }
                    if let Some(window) = &motion.crop {
                        track.window = Some(WindowTrack {
                            x: window
                                .x
                                .as_ref()
                                .map(property)
                                .unwrap_or_else(|| Property::constant(0.0)),
                            y: window
                                .y
                                .as_ref()
                                .map(property)
                                .unwrap_or_else(|| Property::constant(0.0)),
                            w: property(&window.w),
                            h: property(&window.h),
                        });
                    }
                }
                // Grading and audio are not geometry. `crate::grade` reads the
                // first; an audio filter belongs to a later phase, and the plan
                // refuses it rather than this module quietly dropping it.
                Filter::ColorAdjust { .. } | Filter::Volume { .. } | Filter::AudioFade { .. } => {}
            }
        }
        track
    }

    /// Can any property of this clip's geometry move?
    ///
    /// Not "is it the identity": a clip whose `Motion.x` holds `0.0` for its whole
    /// length is a constant property, and one that is nowhere near the identity —
    /// a static `Scale { 200, 100 }` on a 400x200 canvas — is a constant clip with
    /// a real transform. Both are decided by [`TransformTrack::at`], against the
    /// picture actually in hand.
    pub fn is_animated(&self) -> bool {
        !(self.pan_x.is_constant()
            && self.pan_y.is_constant()
            && self.scale_x.is_constant()
            && self.scale_y.is_constant()
            && self.rotate.is_constant())
            || self.window.is_some()
    }

    /// The transform at a clip-local frame, for a picture of this size.
    ///
    /// `view` is the output scale, and it is here rather than at the sample
    /// because the IR's pan and crop are in **output** pixels: a quarter-size
    /// contact sheet is the same film frame (SPEC C13), so the same 8-pixel pan
    /// must be 2 pixels there. The rotation is a ratio and a factor scale is a
    /// multiplier, so neither is divided — but an *absolute* size is pixels, and
    /// is resolved against the picture in hand. Resolving it at plan time from the
    /// full-size canvas instead would make a preview four times too big, which is
    /// SPEC C13 failing in the least visible way there is.
    pub fn at(&mut self, local: Frame, picture: (u32, u32), view: ViewScale) -> Transform {
        let window = match &mut self.window {
            Some(window) => window.at(local, view),
            None => Rect {
                x: 0,
                y: 0,
                w: picture.0,
                h: picture.1,
            },
        };
        let to_picture = |output_pixels: f64| output_pixels * view.num as f64 / view.den as f64;
        let scale_x = self.scale_x.at(local);
        let scale_y = self.scale_y.at(local);
        let scale = match self.scale_meaning {
            ScaleMeaning::Factor => ScaleFactor {
                x: scale_x as f32,
                y: scale_y as f32,
            },
            ScaleMeaning::Absolute => ScaleFactor {
                x: (to_picture(scale_x) / picture.0 as f64) as f32,
                y: (to_picture(scale_y) / picture.1 as f64) as f32,
            },
        };
        Transform {
            // The pivot is the window's centre, unless the clip named another
            // part of the window to move about. A window is a choice about
            // *which* part of the source is visible, and scaling about its own
            // centre is what makes a moving window a moving window instead of a
            // zoom that happens to be cropped somewhere else.
            //
            // A named pivot is a fraction of the window, resolved here and
            // nowhere else. `x + p.x * w` rather than a stored point, because the
            // window moves: a pivot that is a fraction keeps pointing at the same
            // part of the picture across a crop animation, which is what the
            // document said, and it is also what makes a quarter-size contact
            // sheet the same film frame (SPEC C13).
            pivot: self.pivot.map_or_else(
                || centre_of(window),
                |pivot| Pivot {
                    x: window.x as f32 + pivot.x as f32 * window.w as f32,
                    y: window.y as f32 + pivot.y as f32 * window.h as f32,
                },
            ),
            window,
            scale,
            rotate: self.rotate.at(local) as f32,
            // Pan is the one property the view divides, along with the window: the
            // IR names it in output pixels, and a quarter-size contact sheet is the
            // same film frame (SPEC C13), so an 8-pixel pan is 2 pixels there.
            pan: Point {
                x: to_picture(self.pan_x.at(local)) as f32,
                y: to_picture(self.pan_y.at(local)) as f32,
            },
        }
    }

    /// How many cursor rewinds this track's properties have taken.
    ///
    /// Zero over a forward sweep. It exists because "frames only advance" is
    /// otherwise an unfalsifiable claim about a cursor nobody can see.
    pub fn rewinds(&self) -> u64 {
        self.pan_x.rewinds()
            + self.pan_y.rewinds()
            + self.scale_x.rewinds()
            + self.scale_y.rewinds()
            + self.rotate.rewinds()
    }

    /// The per-frame rewind counter reset, for a frame loop that starts over.
    pub fn rewind(&mut self) {
        self.pan_x.rewind();
        self.pan_y.rewind();
        self.scale_x.rewind();
        self.scale_y.rewind();
        self.rotate.rewind();
        if let Some(window) = &mut self.window {
            window.x.rewind();
            window.y.rewind();
            window.w.rewind();
            window.h.rewind();
        }
    }
}

/// The centre of a rectangle, in the same point coordinates the mapping uses.
///
/// **One definition, two callers.** A window's centre is the pivot whether the
/// window came from a crop curve or from a test's rectangle, and a second copy of
/// `x + w / 2` is a second opinion about where a zoom is centred.
pub fn centre_of(rect: Rect) -> Pivot {
    Pivot {
        x: rect.x as f32 + rect.w as f32 * 0.5,
        y: rect.y as f32 + rect.h as f32 * 0.5,
    }
}

/// Rewrite a curve's keys onto the clip-local clock.
///
/// The IR says which clock a curve's keys are counted in, and the answer is not
/// always the timeline: `Timebase::SourceFrame` counts frames inside the asset,
/// so the same key is the same *picture* wherever the clip is cut from. Getting
/// this wrong moves every key by `src_in`, and it is invisible on a clip at frame
/// zero and wrong on every other clip — which is why the test pins a clip that
/// does not start at zero.
pub fn local(curve: &Curve, src_in: Frame, at: Frame) -> Curve {
    let mut localised = curve.clone();
    localised.keys = curve.to_local(src_in, at);
    localised.timebase = Timebase::Timeline;
    localised
}

// ===========================================================================
// Integer rectangles
// ===========================================================================

/// The canvas as a rectangle.
pub fn canvas_rect(canvas: (u32, u32)) -> Rect {
    Rect {
        x: 0,
        y: 0,
        w: canvas.0,
        h: canvas.1,
    }
}

/// The overlap of two rectangles, or `None` when they do not meet.
///
/// `None` rather than a zero-sized rectangle, because "this shares no pixels" and
/// "this is one pixel at the origin" are different answers and a caller that gets
/// them confused paints a picture nobody asked for.
pub fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let left = a.x.max(b.x);
    let top = a.y.max(b.y);
    let right = (a.x as i64 + a.w as i64).min(b.x as i64 + b.w as i64);
    let bottom = (a.y as i64 + a.h as i64).min(b.y as i64 + b.h as i64);
    if right <= left as i64 || bottom <= top as i64 {
        return None;
    }
    Some(Rect {
        x: left,
        y: top,
        w: (right - left as i64) as u32,
        h: (bottom - top as i64) as u32,
    })
}

/// Widen a rectangle by this many pixels on every side.
fn grow(rect: Rect, pixels: i32) -> Rect {
    Rect {
        x: rect.x - pixels,
        y: rect.y - pixels,
        w: rect.w + 2 * pixels as u32,
        h: rect.h + 2 * pixels as u32,
    }
}

/// Where a box of `inner` pixels sits, centred, inside `outer`.
///
/// Integer division, so the odd pixel goes right and down for both a layer
/// smaller and a layer larger than the canvas. A float would have to be told which
/// way to break the tie, and the answer would then be a rounding mode chosen
/// somewhere other than where the rest of the project's rounding modes live.
pub fn centred_offset(outer: u32, inner: u32) -> i32 {
    ((outer as i64 - inner as i64) / 2) as i32
}

// ===========================================================================
// Sampling
// ===========================================================================

/// Degrees to a cosine and a sine, in radians.
///
/// One function because a rotation is applied in two places — the bounding box and
/// the inverse mapping — and two conversions of the same angle are two chances to
/// disagree about where the picture went.
fn trig(degrees: f32) -> (f32, f32) {
    let radians = degrees.to_radians();
    (radians.cos(), radians.sin())
}

/// One sample of a plane at a source coordinate, in index space.
///
/// Two kernels, chosen per axis by [`kernel_for`], and no arithmetic of its own
/// beyond the two-dimensional composition of the one-dimensional ones:
///
/// * **Bilinear** is a lerp of a lerp. The vertical fraction is taken from the
///   *unclamped* floor, so a coordinate off either end resolves both rows to the
///   same sample and holds the edge value — which is `bilinear_sample`'s documented
///   policy, applied rather than re-decided, and the reason an integer coordinate
///   comes back bit for bit.
/// * **Area** is a box average, and is the only one of the two that is correct when
///   a destination pixel covers more than one source pixel. The horizontal pass is
///   `area_sample` and the vertical pass weights those results by the vertical
///   overlap, which is the same separable composition `resample_plane` performs,
///   and divides by the total overlap — so a footprint hanging over the edge
///   averages what exists, again rather than re-deciding an edge policy.
#[derive(Debug, Clone, Copy)]
struct Sampler {
    /// The window's own size, and the domain every clamp, floor and weight in
    /// this file works in. `preimage` returns window-relative coordinates, so
    /// this is what the arithmetic is about.
    size: (u32, u32),
    /// **The plane's row stride, which is the picture's width and not the
    /// window's.** `prepare_planes` sizes the planes for the whole picture and
    /// `transpose_rows` fills the whole picture, so a window narrower than its
    /// picture is a *slice* of a wider buffer, not a buffer of its own.
    ///
    /// Striding by `size.0` instead reads the wrong row for every sample of
    /// every cropped clip — and it is invisible whenever the window is the whole
    /// picture, because then the two widths are the same number. The one
    /// geometry fixture with a narrower window passed for a reason that had
    /// nothing to do with correctness: its scale was 2 and its picture was twice
    /// its window, so the stride error and the scale cancelled in the one
    /// number the test read.
    stride: usize,
    /// Where the window sits inside the picture, added to every row's start.
    origin: (usize, usize),
    half_x: f32,
    half_y: f32,
    kernel_x: Kernel,
    kernel_y: Kernel,
}

impl Sampler {
    /// Build a sampler for a placement's footprint, kernel choice and addressing.
    fn new(placement: &Placement, picture: (u32, u32)) -> Sampler {
        let (half_x, half_y) = placement.footprint();
        Sampler {
            size: (placement.source.w, placement.source.h),
            stride: picture.0 as usize,
            origin: (
                placement.source.x.max(0) as usize,
                placement.source.y.max(0) as usize,
            ),
            half_x,
            half_y,
            kernel_x: placement.kernel_x,
            kernel_y: placement.kernel_y,
        }
    }

    /// One row of the **window**, out of a plane that is the whole picture.
    ///
    /// The single place in this file that knows a plane may be wider than the
    /// window. It exists as a method rather than a closure because `sample` and
    /// `sample_rgb` both need it, and they had each grown their own copy of the
    /// arithmetic — which is how the stride was wrong in two places at once and
    /// the bilinear fast path kept disagreeing with the general one.
    fn row<'a>(&self, plane: &'a [f32], y: usize) -> &'a [f32] {
        let start = (y + self.origin.1) * self.stride + self.origin.0;
        &plane[start..start + self.size.0 as usize]
    }

    fn sample(&self, plane: &[f32], ix: f32, iy: f32) -> f32 {
        let (width, height) = (self.size.0 as usize, self.size.1 as usize);
        if width == 0 || height == 0 {
            return 0.0;
        }
        // Window-relative row `y` is picture row `origin.1 + y`, starting at the
        // window's own x. Every coordinate in here stays window-relative; only
        // `row` knows the plane is bigger than the window.
        let row = |y: usize| self.row(plane, y);

        if self.kernel_y == Kernel::Bilinear {
            let at = self.bilinear_position(ix, iy, width, height);
            let low_sample = self.fetch_bilinear(&at, row(at.low));
            return low_sample
                + (self.fetch_bilinear(&at, row(at.high)) - low_sample) * at.fraction;
        }

        let across = |slice: &[f32]| match self.kernel_x {
            Kernel::Bilinear => bilinear_sample(slice, ix),
            Kernel::Area => area_sample(slice, ix - self.half_x, ix + self.half_x),
        };
        let low = (iy - self.half_y).max(0.0);
        let high = (iy + self.half_y).min(height as f32);
        if high <= low {
            return 0.0;
        }
        let first = low.floor() as usize;
        let last = (high.ceil() as usize).min(height);
        let mut weighted = 0.0f32;
        let mut weight = 0.0f32;
        for y in first..last {
            let overlap = ((y as f32 + 1.0).min(high) - (y as f32).max(low)).max(0.0);
            if overlap == 0.0 {
                continue;
            }
            weighted += overlap * across(row(y));
            weight += overlap;
        }
        if weight == 0.0 {
            return 0.0;
        }
        weighted / weight
    }

    /// All three planes at one source position.
    ///
    /// The three channels of a pixel share a source position, and every clamp,
    /// floor, index and weight in a bilinear sample depends on that position
    /// and the picture's shape rather than on the channel. Resolving it once
    /// here and reading three planes against it is `sample`'s arithmetic with the
    /// same operands in the same order — it is performed once rather than three
    /// times, which is the whole of the saving and the whole of the risk.
    ///
    /// The area kernels fall through to [`Sampler::sample`], which stays their
    /// only implementation.
    fn sample_rgb(&self, planes: &[Vec<f32>; 3], ix: f32, iy: f32, out: &mut [f32; 3]) {
        let (width, height) = (self.size.0 as usize, self.size.1 as usize);
        if width == 0
            || height == 0
            || self.kernel_x != Kernel::Bilinear
            || self.kernel_y != Kernel::Bilinear
        {
            for (channel, plane) in planes.iter().enumerate() {
                out[channel] = self.sample(plane, ix, iy);
            }
            return;
        }
        let at = self.bilinear_position(ix, iy, width, height);
        for (channel, plane) in planes.iter().enumerate() {
            let row = |y: usize| self.row(plane, y);
            let low_sample = self.fetch_bilinear(&at, row(at.low));
            out[channel] =
                low_sample + (self.fetch_bilinear(&at, row(at.high)) - low_sample) * at.fraction;
        }
    }

    /// A bilinear position: the two rows to read, the weight between them, and
    /// the horizontal address, all independent of the channel.
    fn bilinear_position(&self, ix: f32, iy: f32, width: usize, height: usize) -> BilinearPosition {
        let floor = iy.floor();
        let last = height as f32 - 1.0;
        BilinearPosition {
            across: BilinearAddress::resolve(ix, width),
            low: floor.clamp(0.0, last) as usize,
            high: (floor + 1.0).clamp(0.0, last) as usize,
            fraction: iy - floor,
            ix,
        }
    }

    /// One row's contribution at an already-resolved bilinear position.
    fn fetch_bilinear(&self, at: &BilinearPosition, row: &[f32]) -> f32 {
        match self.kernel_x {
            Kernel::Bilinear => at.across.lerp_from(row),
            Kernel::Area => area_sample(row, at.ix - self.half_x, at.ix + self.half_x),
        }
    }
}

/// A bilinear sample's position, resolved once and reused across the channels.
#[derive(Debug, Clone, Copy)]
struct BilinearPosition {
    /// Where this position falls inside a row of `Sampler::size.0` samples.
    across: BilinearAddress,
    /// The rows the vertical kernel reads.
    low: usize,
    high: usize,
    /// How much of `high`'s row shows through, in `[0, 1)`.
    fraction: f32,
    /// The un-clamped horizontal coordinate, which only the area kernel reads.
    ix: f32,
}
