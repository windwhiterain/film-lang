//! Geometry against closed-form values: the pan, the scale, the rotation, the
//! edge, and the order.
//!
//! Every expected number in this file was worked out on paper from the transform
//! `dest = pivot + R(theta) * (S * (src - pivot)) + pan` with pixel centres at
//! `i + 0.5` — not read back out of the implementation, and not compared against
//! ffmpeg. That is the whole reason this phase is safe to land: Phase 1 took away
//! the oracle, so a wrong coefficient can no longer be discovered by comparing two
//! wrong paths.
//!
//! No ffmpeg and no media: the compositor's geometry is a function of numbers, and
//! a fixture that decodes a video would add a subprocess and a codec to a test
//! whose subject is arithmetic.

use film_exec::Scale;
use film_exec::geom::{
    Pivot, Placed, Point, ScaleFactor, Transform, canvas_rect, centred_offset, intersect,
};
use film_exec::numeric::Finish;

// ===========================================================================
// Fixtures
// ===========================================================================

/// A picture whose every pixel is uniquely identifiable, with values that are
/// exact in `f32`.
///
/// Red is `x / 8` on an eight-wide canvas, so it is a power of two at every
/// column and a mean of two of them is exact too. That matters: the identity and
/// pan tests compare `to_bits()`, and a fixture whose values were thirds would
/// make a one-unit-in-the-last-place wobble look like a failure of the geometry
/// rather than of the fixture.
fn ramp(width: u32, height: u32) -> Vec<f32> {
    let mut out = Vec::with_capacity(width as usize * height as usize * 3);
    for y in 0..height {
        for x in 0..width {
            out.push(x as f32 / 8.0);
            out.push(y as f32 / height as f32);
            out.push(0.5);
        }
    }
    out
}

/// The red channel of one pixel.
fn red(picture: &[f32], width: u32, x: u32, y: u32) -> f32 {
    picture[((y as usize * width as usize) + x as usize) * 3]
}

/// Light one pixel's red channel, named by its coordinates.
///
/// The flat index of a pixel is `(y * width + x) * 3`, and writing that by hand
/// is how this file once lit `(0, 1)` while the comment beside it said
/// `(3, 1)`: on a four-wide picture `4 * 3` is the first pixel of the second
/// row, not the last pixel of it. The mistake survived because the crop window
/// in that test covered both pixels, so the assertion passed either way and the
/// order it claimed to be testing went untested.
fn light(picture: &mut [f32], width: u32, x: u32, y: u32) {
    picture[((y as usize * width as usize) + x as usize) * 3] = 1.0;
}

/// Bar pattern: two 40-pixel bars, at x = 80 and x = 240, on a 400-wide picture.
///
/// The spacing of 160 is the number `film_exec::numeric::Finish` carries a
/// measurement for, and it is the number the crop-versus-refit question is about:
/// at 1.25x the spacing must become **200**, and under a refit it stays 160. The
/// bars are 40 wide rather than one pixel so that a magnified edge is a clean
/// ramp and the crossing of the midpoint lands on a whole pixel, which is what
/// makes the measurement below exact rather than approximate.
fn bars(width: u32, height: u32) -> Vec<f32> {
    let mut out = vec![0.25; width as usize * height as usize * 3];
    for y in 0..height {
        for x in 0..width {
            if (80..120).contains(&x) || (240..280).contains(&x) {
                out[((y as usize * width as usize) + x as usize) * 3] = 1.0;
            }
        }
    }
    out
}

/// Whether the layer covers a pixel, named by its coordinates rather than by a
/// flattened index: `covered[1 * 8 + 4]` says "row one, column four" twice and
/// reads as arithmetic the second time.
fn covers(placed: &Placed, width: u32, x: u32, y: u32) -> bool {
    placed.covered[(y as usize * width as usize) + x as usize]
}

/// The leftmost column of each bar in a row: the first pixel above the midpoint
/// between the bar and the background.
///
/// Measured rather than computed, because "the bars moved" is the claim under
/// test and a test that computed where they should be would be assuming the
/// answer. The midpoint `0.625` is halfway between the bar's `1.0` and the
/// background's `0.25`.
fn bar_edges(row: &[f32], width: u32, y: u32) -> Vec<u32> {
    let mut edges = Vec::new();
    for x in 0..width {
        if red(row, width, x, y) > 0.625 {
            edges.push(x);
        }
    }
    // Collapse each run to its first column.
    let mut firsts = Vec::new();
    for (index, x) in edges.iter().enumerate() {
        if index == 0 || *x != edges[index - 1] + 1 {
            firsts.push(*x);
        }
    }
    firsts
}

// ===========================================================================
// The pan — the defect this phase exists to fix
// ===========================================================================

/// **A pan moves the picture.** The test that would have caught the live defect.
///
/// An 8x2 picture panned by +2 pixels. Worked out: the pivot is the picture
/// centre `(4, 1)`, so for canvas pixel `x` the source *point* is
/// `4 + (x + 0.5 - 4 - 2) = x - 1.5`, the source *index* is `x - 2`, and every
/// index from 0 upwards is an integer — so the shift is exact rather than
/// interpolated, and `bilinear_sample` at an integer coordinate returns its lower
/// sample with a zero weight on the upper one.
///
/// So `out[2] == in[0]` and `out[7] == in[5]`, bit for bit.
///
/// The first two columns are **uncovered** rather than clamped, and that is a
/// distinction the rest of this file depends on: a pixel whose whole footprint
/// misses the picture has no source behind it, so the layer must leave the canvas
/// alone there. The footprint of column 0 spans source indices `[-2.5, -1.5]` and
/// the picture starts at `-0.5`, so it misses by a whole pixel. Clamping is for
/// the pixels that *straddle* the edge, which is what
/// `a_half_pixel_pan_lands_between_two_pixels` is about.
///
/// The old renderer registered these curves, cut spans on their boundaries, spent
/// filter chains on them, and never read them: the output of this transform was
/// the input of it.
#[test]
fn a_pan_lands_the_picture_where_it_was_asked_to() {
    let picture = ramp(8, 2);
    let mut transform = Transform::identity((8, 2));
    transform.pan = Point { x: 2.0, y: 0.0 };

    let mut placed = Placed::new((8, 2));
    let drawn = transform.draw(&mut placed, &picture, (8, 2));

    assert_eq!(drawn.covered, 12, "six columns of two, not eight");
    assert!(
        !covers(&placed, 8, 0, 0) && !covers(&placed, 8, 1, 0),
        "nothing behind them"
    );
    for y in 0..2u32 {
        for x in 2..8u32 {
            assert_eq!(
                red(&placed.rgb, 8, x, y).to_bits(),
                red(&picture, 8, x - 2, y).to_bits(),
                "pixel ({x}, {y}) must be the input's ({}, {y}), exactly",
                x - 2
            );
        }
    }
    // And the picture is not where it was, which is the assertion the defect
    // would have failed.
    assert_ne!(
        placed.rgb, picture,
        "a pan of two pixels must not return the input"
    );
}

/// A pan in the other direction leaves the last two columns uncovered and holds
/// the right-hand source column, so the two pan tests together pin the sign of `x`
/// as well as the magnitude.
#[test]
fn a_pan_to_the_left_holds_the_right_edge() {
    let picture = ramp(8, 2);
    let mut transform = Transform::identity((8, 2));
    transform.pan = Point { x: -2.0, y: 0.0 };

    let mut placed = Placed::new((8, 2));
    let drawn = transform.draw(&mut placed, &picture, (8, 2));

    assert_eq!(drawn.covered, 12, "the other end is the one that is empty");
    assert!(!covers(&placed, 8, 6, 1) && !covers(&placed, 8, 7, 1));
    for y in 0..2u32 {
        for x in 0..6u32 {
            assert_eq!(
                red(&placed.rgb, 8, x, y).to_bits(),
                red(&picture, 8, x + 2, y).to_bits(),
                "pixel ({x}, {y}) is the input's ({}, {y})",
                x + 2
            );
        }
        assert_eq!(
            red(&placed.rgb, 8, 5, y),
            7.0 / 8.0,
            "the last source column"
        );
    }
}

/// A pan of half a pixel is a different picture from a pan of none, and a
/// different picture from a pan of one.
///
/// Worked out for +0.5: the source index is `4 + (x + 0.5 - 4 - 0.5) - 0.5 = x - 0.5`,
/// a half-integer, so every pixel is an even mix of two source columns. Column 0
/// clamps to the first column, column 1 is `(0 + 0.125) / 2 = 0.0625` exactly, and
/// column 2 is `(0.125 + 0.25) / 2 = 0.1875`. An implementation that rounded the
/// pan to whole pixels would return the input unchanged and pass a "did it move"
/// check on integers.
#[test]
fn a_half_pixel_pan_lands_between_two_pixels() {
    let picture = ramp(8, 2);
    let mut transform = Transform::identity((8, 2));
    transform.pan = Point { x: 0.5, y: 0.0 };

    let mut placed = Placed::new((8, 2));
    transform.draw(&mut placed, &picture, (8, 2));

    assert_eq!(red(&placed.rgb, 8, 0, 0), 0.0, "clamped at the left edge");
    assert_eq!(red(&placed.rgb, 8, 1, 0), 0.0625);
    assert_eq!(red(&placed.rgb, 8, 2, 0), 0.1875);
    assert_eq!(red(&placed.rgb, 8, 3, 0), 0.3125);
    assert_ne!(placed.rgb, picture);
}

/// The vertical pan is a separate curve from the horizontal one, so it has to be
/// a separate fact. `y` grows downwards here, so `+1` moves the picture down and
/// leaves the top row uncovered.
#[test]
fn a_vertical_pan_moves_down_the_picture() {
    let picture = ramp(8, 2);
    let mut transform = Transform::identity((8, 2));
    transform.pan = Point { x: 0.0, y: 1.0 };

    let mut placed = Placed::new((8, 2));
    let drawn = transform.draw(&mut placed, &picture, (8, 2));

    assert_eq!(drawn.covered, 8, "one row of eight");
    assert!(
        !covers(&placed, 8, 0, 0),
        "the top row has nothing behind it"
    );
    // The whole surviving row is the input's first row, bit for bit.
    for x in 0..8usize {
        for channel in 0..3 {
            assert_eq!(
                placed.rgb[(8 + x) * 3 + channel].to_bits(),
                picture[x * 3 + channel].to_bits(),
                "row 1 column {x} channel {channel}"
            );
        }
    }
}

// ===========================================================================
// Scale, and the crop that must not become a refit
// ===========================================================================

/// **A push-in crops its overflow.** The measurement, restated on paper.
///
/// A 400x200 picture at 1.25 about the picture centre `(200, 100)`. The scale
/// preserves the aspect ratio, so the picture becomes 500x250 on a 400x200 canvas
/// and the overflow is cropped — `Finish::Crop`. The bars start at 80 and 240,
/// spacing 160, and move to `200 + 1.25 * (80 - 200) = 50` and
/// `200 + 1.25 * (240 - 200) = 250`, spacing **200 = 160 * 1.25 exactly**.
///
/// The failure this pins is a refit. A uniform zoom does not change the aspect
/// ratio, so re-fitting its result with `force_original_aspect_ratio` is the
/// identity: the bars would land back at 80 and 240 and the spacing would still be
/// 160, with the only evidence that anything happened being resampling blur. The
/// assertion is therefore on the *spacing*, and on it not being the spacing of the
/// untransformed picture.
#[test]
fn a_push_in_crops_its_overflow_instead_of_refitting() {
    let picture = bars(400, 200);
    let before = bar_edges(&picture, 400, 100);
    assert_eq!(before, vec![80, 240], "the fixture is the measurement");
    assert_eq!(before[1] - before[0], 160);

    let mut transform = Transform::identity((400, 200));
    transform.scale = ScaleFactor { x: 1.25, y: 1.25 };
    let mut placed = Placed::new((400, 200));
    let drawn = transform.draw(&mut placed, &picture, (400, 200));

    assert_eq!(drawn.finish, Finish::Crop, "a push-in crops");
    assert_eq!(drawn.bbox.w, 500, "the picture grew to 500 before cropping");
    assert_eq!(drawn.bbox.h, 250);
    let after = bar_edges(&placed.rgb, 400, 100);
    assert_eq!(
        after[1] - after[0],
        200,
        "the spacing must be 160 * 1.25: a refit would leave it 160"
    );
    assert_eq!(
        (after[1] - after[0]) as f32 / (before[1] - before[0]) as f32,
        1.25,
        "the measured spacing ratio, which is the claim"
    );
    assert_ne!(after[1] - after[0], before[1] - before[0]);
}

/// A pull-back has nothing outside the frame to reveal, so it centres and leaves
/// the rest of the canvas alone. The bars at 0.5 land at
/// `200 + 0.5 * (80 - 200) = 140` and `200 + 0.5 * 40 = 220`: spacing 80, half of
/// 160. And the layer covers exactly a 200x100 rectangle in the middle, because a
/// magnified answer to a pull-back would be a picture nobody asked for.
#[test]
fn a_pull_back_centres_instead_of_magnifying() {
    let picture = bars(400, 200);
    let mut transform = Transform::identity((400, 200));
    transform.scale = ScaleFactor { x: 0.5, y: 0.5 };
    let mut placed = Placed::new((400, 200));
    let drawn = transform.draw(&mut placed, &picture, (400, 200));

    assert_eq!(drawn.finish, Finish::Pad);
    assert_eq!(
        drawn.bbox,
        film_exec::plan::Rect {
            x: 100,
            y: 50,
            w: 200,
            h: 100
        }
    );
    assert_eq!(drawn.covered, 200 * 100, "exactly the smaller picture");
    let after = bar_edges(&placed.rgb, 400, 100);
    assert_eq!(after[1] - after[0], 80, "half the spacing, not more of it");
}

/// The scale factor is the curve's, and it runs the way it says. Inverting it —
/// dividing where the code multiplies — puts the bars at 104 and 232, spacing
/// 128, which is a different picture and not a rounding.
#[test]
fn the_scale_direction_is_the_one_that_was_asked_for() {
    let picture = bars(400, 200);
    let mut transform = Transform::identity((400, 200));
    transform.scale = ScaleFactor { x: 1.25, y: 1.25 };
    let mut placed = Placed::new((400, 200));
    transform.draw(&mut placed, &picture, (400, 200));
    let magnified = bar_edges(&placed.rgb, 400, 100);

    let mut transform = Transform::identity((400, 200));
    transform.scale = ScaleFactor {
        x: 1.0 / 1.25,
        y: 1.0 / 1.25,
    };
    let mut placed = Placed::new((400, 200));
    transform.draw(&mut placed, &picture, (400, 200));
    let shrunk = bar_edges(&placed.rgb, 400, 100);

    assert!(magnified[1] - magnified[0] > 160, "1.25 widens the spacing");
    assert!(shrunk[1] - shrunk[0] < 160, "0.8 narrows it");
    assert_ne!(magnified, shrunk);
}

/// A crop window is applied before the scale, and the two together are the
/// frame-accurate push-in: a 200x100 window out of a 400x200 picture at 2.0 is
/// exactly the canvas, so the result is a magnification of real source pixels
/// with no resampling up outside the window and no refit.
///
/// The bar at source 80..120 lands at canvas 160. Worked out: the window's centre
/// `(100, 50)` is the pivot, and a pivot's image is pinned at the canvas centre
/// `(200, 100)`, so source point 80 lands at `200 + 2 * (80 - 100)`. The other
/// order gives a different answer and not a subtly one: scaling about the
/// *picture's* centre `(200, 100)` would put it at `200 + 2 * (80 - 200) = -40`,
/// off the canvas entirely. So this is also the order test for a scale, and it
/// is the one place the two orders disagree by more than a pixel.
#[test]
fn a_crop_window_is_the_first_thing_that_happens() {
    let picture = bars(400, 200);
    let window = film_exec::plan::Rect {
        x: 0,
        y: 0,
        w: 200,
        h: 100,
    };
    let mut transform = Transform::identity((400, 200));
    transform.pivot = film_exec::geom::centre_of(window);
    transform.window = window;
    transform.scale = ScaleFactor { x: 2.0, y: 2.0 };
    let mut placed = Placed::new((400, 200));
    let drawn = transform.draw(&mut placed, &picture, (400, 200));

    assert_eq!(drawn.finish, Finish::Crop, "200 * 2 is the canvas exactly");
    let after = bar_edges(&placed.rgb, 400, 50);
    assert_eq!(after.len(), 1, "only one bar is inside the window");
    assert_eq!(
        after[0], 160,
        "doubled about the window's centre, pinned at the canvas centre, not 80 * 2"
    );
}

// ===========================================================================
// Rotation: the output size, the sign, the pivot, and the corner
// ===========================================================================

/// **A rotation states its output size.** 4x2 by 90 degrees is 2x4.
///
/// `|cos 90| * 4 + |sin 90| * 2 = 0 + 2 = 2` and the other way round gives 4, so
/// the bounding box is 2x4, `even_pixel` leaves both alone, and the box is placed
/// at `centred_offset(4, 2) = 1` across and `0` down on a 4x4 canvas. The old
/// static path emitted `rotate=<degrees>` with no `ow` / `oh` at all, so the frame
/// kept its size and ffmpeg filled the vacated corners — a fill nobody verified.
#[test]
fn a_rotation_names_its_output_size() {
    let mut transform = Transform::identity((4, 2));
    transform.rotate = 90.0;
    let placement = transform.place((4, 2), (4, 4)).expect("a placement");
    assert_eq!(placement.bbox.w, 2, "90 degrees swaps the axes");
    assert_eq!(placement.bbox.h, 4);
    assert_eq!(placement.bbox.x, 1, "centred in the canvas");
    assert_eq!(placement.bbox.y, 0);
}

/// 30 degrees on 8x2 is 8x6, which is the case where a bounding box and the
/// picture inside it differ and the corners are vacated.
///
/// `0.866025 * 8 + 0.5 * 2 = 7.928` rounds to 8 and `0.5 * 8 + 0.866025 * 2 =
/// 5.732` rounds to 6, so the box is 8x6 on an 8x8 canvas at `(0, 1)`.
#[test]
fn an_oblique_rotation_names_its_output_size_too() {
    let mut transform = Transform::identity((8, 2));
    transform.rotate = 30.0;
    let placement = transform.place((8, 2), (8, 8)).expect("a placement");
    assert_eq!((placement.bbox.w, placement.bbox.h), (8, 6));
    assert_eq!((placement.bbox.x, placement.bbox.y), (0, 1));
}

/// **The corner is not painted.** The vacated corner shows what is beneath.
///
/// Worked out for the 8x2 picture at 30 degrees: canvas pixel `(0, 7)` has point
/// `(0.5, 7.5)`, and the pivot's image is the canvas centre `(4, 4)`, so
/// `dx = -3.5` and `dy = 3.5`; the pre-image is `(-0.78, 2.28)`, and the
/// footprint's half-width is `(0.866 + 0.5) / 2 = 0.683`, so it spans
/// `-1.46 .. -0.10` horizontally — entirely left of a picture that starts at
/// `x = 0`. There is no source there, so this pixel belongs to nobody and the
/// layer must leave it alone.
#[test]
fn a_rotations_vacated_corner_is_left_uncovered() {
    let mut transform = Transform::identity((8, 2));
    transform.rotate = 30.0;
    let picture = ramp(8, 2);
    let mut placed = Placed::new((8, 8));
    let drawn = transform.draw(&mut placed, &picture, (8, 2));

    assert!(drawn.covered > 0, "something of the picture is there");
    assert!(
        drawn.covered < 8 * 6,
        "an 8x2 picture cannot fill an 8x6 box: {} of 48",
        drawn.covered
    );
    assert!(
        !covers(&placed, 8, 0, 7),
        "the bottom-left corner of the box is vacated"
    );
    // Where the pivot's image is, which is the canvas centre `(4, 4)` and is
    // therefore the one pixel the picture is certainly in: canvas point
    // `(4.5, 4.5)` is `(0.5, 0.5)` from that centre, whose pre-image
    // `(4.18, 1.68)` has a footprint spanning `1.00 .. 2.37` vertically inside a
    // picture that ends at `y = 2`.
    assert!(
        covers(&placed, 8, 4, 4),
        "the pivot's image, which is the canvas centre, is not there"
    );
}

/// And the consequence, at the composite: a layer rotated over a canvas that is
/// already something else leaves that something else showing. This is the "corner
/// fill" the old path left to ffmpeg, decided here instead: **nothing**, which is
/// the only answer that is not a colour.
#[test]
fn a_rotation_composites_over_what_is_beneath_it() {
    let mut transform = Transform::identity((8, 2));
    transform.rotate = 30.0;
    let picture = ramp(8, 2);
    let mut placed = Placed::new((8, 8));
    transform.draw(&mut placed, &picture, (8, 2));

    // The same call the render loop makes, over a canvas that is not black.
    let mut canvas = vec![0.75f32; 8 * 8 * 3];
    for run in placed.runs() {
        let start = run.offset(8);
        let len = run.floats();
        film_exec::blend::paint_into(
            &mut canvas[start..start + len],
            &placed.rgb[start..start + len],
            film_exec::Working::Linear,
            film_exec::Paint::OPAQUE,
        );
    }
    assert_eq!(
        canvas[(7 * 8) * 3],
        0.75,
        "the vacated corner still shows the layer below"
    );
    // Inside the box, not merely inside the canvas: row 0 of an 8x8 canvas is
    // above the 8x6 box entirely, so sampling there would have asserted "not
    // painted" while claiming to assert "painted". Pixel (4, 4) is the pivot's
    // image and is covered, so it must carry the picture's value.
    assert!(
        (canvas[(4 * 8 + 4) * 3] - 0.75).abs() > 0.01,
        "and inside the box the picture is not a no-op: {}",
        canvas[(4 * 8 + 4) * 3]
    );
}

/// The rotation's direction and its pivot, from a single corner pixel.
///
/// A picture with one lit pixel at its top-left, rotated 90 degrees
/// counter-clockwise **on screen**: the top-left corner moves to the bottom-left.
/// Worked out: the source point `(0.5, 0.5)` is `(-1.5, -0.5)` from the pivot
/// `(2, 1)`, and `R(90) * (-1.5, -0.5) = (-0.5, 1.5)`. The pivot's **image** is
/// the canvas centre `(2, 2)` — not the pivot's own coordinate — so it lands at
/// `(1.5, 3.5)`: pixel `(1, 3)` of a 2x4 box at `(1, 0)`, the bottom-left of the
/// box. A clockwise rotation would put it at the top-right, and a pivot at the
/// origin would put it outside the box entirely, so one test pins the sign, the
/// pivot and the box. The one-row shift from `(1, 2)` is the centring rule: a
/// 4x2 picture's centre is `(2, 1)`, which is not the centre of a 4x4 canvas.
///
/// Pixel `(1, 2)` reads `0.5` and is excluded by the threshold above, and that is
/// the half-covered boundary rather than a second lit pixel: its footprint is a
/// quarter of the way into the source and half of the way out of it.
#[test]
fn a_rotation_turns_counter_clockwise_about_the_pivot() {
    let mut picture = vec![0.0f32; 4 * 2 * 3];
    light(&mut picture, 4, 0, 0);
    let mut transform = Transform::identity((4, 2));
    transform.rotate = 90.0;

    let mut placed = Placed::new((4, 4));
    transform.draw(&mut placed, &picture, (4, 2));

    let lit: Vec<(u32, u32)> = (0..4u32)
        .flat_map(|y| (0..4u32).map(move |x| (x, y)))
        .filter(|(x, y)| covers(&placed, 4, *x, *y) && red(&placed.rgb, 4, *x, *y) > 0.5)
        .collect();
    assert_eq!(lit, vec![(1, 3)], "one lit pixel, bottom-left of the box");
}

// ===========================================================================
// The order
// ===========================================================================

/// **The order is crop, then scale, then rotate, then pan** — and the test that
/// pins it is a pair of operations that do not commute.
///
/// A 4x2 picture lit at its top-left `(0, 0)` and bottom-right `(3, 1)`. Crop the
/// top-left 2x2, which keeps the first lit pixel, then rotate that 2x2 by 90
/// degrees: the crop's pivot is `(1, 1)`, the pivot's image is the canvas centre
/// `(1, 1)`, the pixel is at `(-0.5, -0.5)` from it, and
/// `R(90) * (-0.5, -0.5) = (-0.5, 0.5)`, so it lands at `(0.5, 1.5)` — pixel
/// `(0, 1)`, the bottom-left of a 2x2 box.
///
/// The other order gives the opposite answer. Rotate the 4x2 by 90 first, which is
/// a 2x4 box, and the two lit pixels land at `(0, 2)` and `(1, -1)` — one below
/// the canvas and one above it, so the same 2x2 result is **entirely dark**. So
/// "is there a lit pixel in the result" is the difference between the two orders,
/// and this is the geometry equivalent of the defect this phase also fixes: two
/// paths, one document, two pictures.
#[test]
fn the_composition_order_is_crop_then_rotate() {
    let mut picture = vec![0.0f32; 4 * 2 * 3];
    light(&mut picture, 4, 0, 0);
    light(&mut picture, 4, 3, 1);

    let mut transform = Transform::identity((4, 2));
    // The pivot is declared, so declaring a window does not move it. The
    // compositor sets both together; a caller that names only one has to say which
    // centre it means, which is the whole point of declaring it.
    transform.window = film_exec::plan::Rect {
        x: 0,
        y: 0,
        w: 2,
        h: 2,
    };
    transform.pivot = film_exec::geom::centre_of(transform.window);
    transform.rotate = 90.0;
    assert_eq!(
        transform.pivot,
        Pivot { x: 1.0, y: 1.0 },
        "the window's centre"
    );

    let mut placed = Placed::new((2, 2));
    let drawn = transform.draw(&mut placed, &picture, (4, 2));

    assert_eq!((drawn.bbox.w, drawn.bbox.h), (2, 2));
    let lit = (0..2u32)
        .flat_map(|y| (0..2u32).map(move |x| (x, y)))
        .filter(|(x, y)| red(&placed.rgb, 2, *x, *y) > 0.5)
        .collect::<Vec<_>>();
    assert_eq!(
        lit,
        vec![(0, 1)],
        "crop first keeps the top-left pixel, which rotation then carries to the \
         bottom-left; rotating first would have cropped both lit pixels away"
    );
}

/// The pivot is declared, not defaulted where it is used: a transform that names
/// one uses it.
///
/// The claim is a **displacement**, so it is asserted as one. The pivot's image
/// is always the canvas centre `200`, so a source point `x` lands at
/// `200 + 2 * (x - pivot.x)`. Naming the origin gives `200 + 2 * 80 = 360`; the
/// default pivot, the picture's own centre `200`, gives
/// `200 + 2 * (80 - 200) = -40`, off the canvas. The two mappings differ by
/// `scale * centre = 2 * 200 = 400` pixels for **every** source point, and that
/// constant displacement is the whole content of "the named pivot is the one
/// used" — it is why one of the two answers cannot be derived from the other.
#[test]
fn a_named_pivot_is_the_pivot_that_is_used() {
    let picture = bars(400, 200);

    let mut named = Transform::identity((400, 200));
    named.scale = ScaleFactor { x: 2.0, y: 2.0 };
    named.pivot = Pivot { x: 0.0, y: 0.0 };
    let named_placement = named.place((400, 200), (400, 200)).expect("a placement");
    let mut named_placed = Placed::new((400, 200));
    named.draw(&mut named_placed, &picture, (400, 200));
    let named_edge = bar_edges(&named_placed.rgb, 400, 100);

    let mut centred = Transform::identity((400, 200));
    centred.scale = ScaleFactor { x: 2.0, y: 2.0 };
    let centred_placement = centred.place((400, 200), (400, 200)).expect("a placement");
    let mut centred_placed = Placed::new((400, 200));
    centred.draw(&mut centred_placed, &picture, (400, 200));
    let centred_edge = bar_edges(&centred_placed.rgb, 400, 100);

    assert_eq!(
        named_placement.bbox.x, 200,
        "the origin's image is the canvas centre, and the box grows right from it"
    );
    assert_eq!(
        named_edge,
        vec![360],
        "bar 1 at source 80 lands at 200 + 2 * 80; the other bar leaves the canvas"
    );
    assert_eq!(
        centred_placement.bbox.x, -200,
        "the default pivot centres the box instead, so it starts left of the canvas"
    );
    assert_eq!(
        centred_edge,
        vec![0, 280],
        "bar 1 is clipped to column 0 and bar 2 is at 200 + 2 * (240 - 200)"
    );
    assert_eq!(
        named_placement.bbox.x - centred_placement.bbox.x,
        400,
        "and the two placements differ by scale * centre, for every source point"
    );
}

// ===========================================================================
// Identity
// ===========================================================================

/// **An identity transform returns the picture bit for bit.** No fast path.
///
/// `scale 1.0`, `rotate 0`, `pan 0` and no window is a real transform, and it is
/// resampled rather than short-circuited. The reason to want that is not
/// performance: if identity were a branch, this test would be a statement about
/// the branch, and a half-pixel error under a partial transform would be one bug
/// away from being one under the full one.
#[test]
fn an_identity_transform_returns_the_picture_bit_for_bit() {
    let picture = ramp(8, 2);
    let transform = Transform::identity((8, 2));
    assert!(transform.is_identity((8, 2)));

    let mut placed = Placed::new((8, 2));
    let drawn = transform.draw(&mut placed, &picture, (8, 2));

    assert_eq!(drawn.covered, 16);
    for (index, (got, want)) in placed.rgb.iter().zip(picture.iter()).enumerate() {
        assert_eq!(
            got.to_bits(),
            want.to_bits(),
            "sample {index}: {got} is not the input's {want}"
        );
    }
}

// ===========================================================================
// Edges
// ===========================================================================

/// **The edge clamps, and it does not wrap.** The two directions, and the reason a
/// whole-pixel pan cannot show it.
///
/// A whole-pixel pan gives every destination column a footprint that is either
/// wholly inside the picture or wholly outside it, so there is nothing to clamp:
/// the columns with no picture behind them are *uncovered*, which is what
/// `a_pan_lands_the_picture_where_it_was_asked_to` asserts. Clamping is about the
/// columns that **straddle** the edge, and only a fractional pan produces one.
///
/// Pan +2.5: the source index is `x - 2.5`, so column 2 sits at index `-0.5` and
/// clamps to the *first* column, `0.0`. A wrap would hand it the last column,
/// `0.875`, and a missing clamp would read past the end. Pan -2.5 puts column 5 at
/// index `7.5`, whose bilinear upper sample is itself, so it holds the *last*
/// column exactly — `0.875`, and not the `0.0` a wrap would give.
#[test]
fn the_edge_clamps_rather_than_wrapping() {
    let picture = ramp(8, 2);

    let mut right = Transform::identity((8, 2));
    right.pan = Point { x: 2.5, y: 0.0 };
    let mut placed = Placed::new((8, 2));
    right.draw(&mut placed, &picture, (8, 2));
    assert!(
        covers(&placed, 8, 2, 0),
        "the straddling column is still covered"
    );
    assert_eq!(
        red(&placed.rgb, 8, 2, 0),
        0.0,
        "clamped to the first column"
    );
    assert_ne!(
        red(&placed.rgb, 8, 2, 0),
        red(&picture, 8, 7, 0),
        "not wrapped to the last column"
    );

    let mut left = Transform::identity((8, 2));
    left.pan = Point { x: -2.5, y: 0.0 };
    let mut placed = Placed::new((8, 2));
    left.draw(&mut placed, &picture, (8, 2));
    assert!(covers(&placed, 8, 5, 0), "and so is the mirror of it");
    assert_eq!(
        red(&placed.rgb, 8, 5, 0),
        7.0 / 8.0,
        "held at the last column"
    );
    assert_ne!(red(&placed.rgb, 8, 5, 0), 0.0, "not wrapped to the first");

    // No transform anywhere in this file may leave a `NaN` behind: a single
    // `NaN` pixel is the one thing no quality gate can see, because every
    // comparison against it is false.
    let mut transform = Transform::identity((8, 2));
    transform.pan = Point { x: 3.25, y: 1.75 };
    let mut placed = Placed::new((8, 2));
    transform.draw(&mut placed, &picture, (8, 2));
    assert!(
        placed.rgb.iter().all(|v| v.is_finite()),
        "a pan of 3.25 by 1.75 produced a value that is not a colour"
    );
}

/// **The kernel is chosen from the ratio, and the two kernels disagree at the
/// edge in ways a test can name.**
///
/// A 4-wide picture at 0.5, so the destination is shorter than the source and
/// `kernel_for` says `Area`. The layer is 2 wide, centred at `x = 1`, and panned
/// +1, so it occupies destination columns 2 and 3. Column 2's source index is
/// `2 + (2.5 - 2 - 1) / 0.5 - 0.5 = 0.5`, and the footprint's half-width is
/// `0.5 / 0.5 = 1.0`, so it averages source index `[-0.5, 1.5]` — clamped to
/// `[0, 1.5]`, which is one whole sample and half of the next. The ramp is `x / 8`,
/// so that is `(1 * 0 + 0.5 * 0.125) / 1.5 = 0.0416667`.
///
/// Bilinear there would have given `0.0625` and a hold-the-edge would have given
/// `0.0`, so this one assertion distinguishes all three candidates and pins the
/// minifying edge to `area_sample`'s documented "average what exists" rather than
/// to a second policy invented here.
#[test]
fn a_minifying_edge_delegates_to_the_area_kernel() {
    let picture = ramp(4, 2);
    let mut transform = Transform::identity((4, 2));
    transform.scale = ScaleFactor { x: 0.5, y: 0.5 };
    transform.pan = Point { x: 1.0, y: 0.0 };

    let mut placed = Placed::new((4, 2));
    let drawn = transform.draw(&mut placed, &picture, (4, 2));
    assert_eq!(drawn.finish, Finish::Pad);
    assert_eq!(
        red(&placed.rgb, 4, 2, 0),
        0.0625 / 1.5,
        "the clamped average"
    );
    assert_ne!(red(&placed.rgb, 4, 2, 0), 0.0625, "not a bilinear lerp");
    assert_ne!(red(&placed.rgb, 4, 2, 0), 0.0, "not a held edge");
}

// ===========================================================================
// The clip rectangle
// ===========================================================================

/// A window entirely outside the picture shares no pixels with it, and a picture
/// entirely off the canvas covers none. Both are `None` and a covered count of
/// zero rather than a degenerate rectangle that something else could grow.
#[test]
fn a_window_outside_the_picture_draws_nothing() {
    let picture = ramp(8, 2);
    let mut transform = Transform::identity((8, 2));
    transform.window = film_exec::plan::Rect {
        x: -400,
        y: 0,
        w: 8,
        h: 2,
    };
    assert!(transform.place((8, 2), (8, 2)).is_none());
    let mut placed = Placed::new((8, 2));
    assert_eq!(transform.draw(&mut placed, &picture, (8, 2)).covered, 0);

    // A window that hangs off the edge keeps what is inside it, and is not
    // silently moved back on: the old renderer clamped `x` and `y` to zero, which
    // reveals source that was not asked for.
    let mut overlapping = Transform::identity((8, 2));
    overlapping.window = film_exec::plan::Rect {
        x: -2,
        y: 0,
        w: 4,
        h: 2,
    };
    let clipped = overlapping
        .place((8, 2), (8, 2))
        .expect("two columns of the picture are inside it")
        .source;
    assert_eq!(
        clipped,
        film_exec::plan::Rect {
            x: 0,
            y: 0,
            w: 2,
            h: 2
        }
    );
}

#[test]
fn two_rectangles_that_do_not_meet_share_nothing() {
    let a = film_exec::plan::Rect {
        x: 0,
        y: 0,
        w: 4,
        h: 4,
    };
    let b = film_exec::plan::Rect {
        x: 8,
        y: 0,
        w: 4,
        h: 4,
    };
    let touching = film_exec::plan::Rect {
        x: 4,
        y: 0,
        w: 4,
        h: 4,
    };
    let overlapping = film_exec::plan::Rect {
        x: 2,
        y: 0,
        w: 4,
        h: 4,
    };
    assert!(intersect(a, b).is_none());
    assert!(intersect(a, a).is_some());
    assert!(
        intersect(a, touching).is_none(),
        "a shared boundary is not a shared pixel: 0..4 and 4..8 are disjoint"
    );
    assert_eq!(
        intersect(a, overlapping),
        Some(film_exec::plan::Rect {
            x: 2,
            y: 0,
            w: 2,
            h: 4
        })
    );
}

/// A layer larger than the canvas is placed with the odd pixel to the right and
/// down, on both axes, and that is integer division rather than a rounding mode
/// chosen next to the arithmetic.
#[test]
fn centring_an_odd_difference_breaks_the_tie_the_same_way_both_ways() {
    assert_eq!(centred_offset(400, 400), 0);
    assert_eq!(centred_offset(400, 500), -50, "larger: the odd pixel right");
    assert_eq!(centred_offset(500, 400), 50);
    assert_eq!(centred_offset(401, 400), 0);
    assert_eq!(
        centred_offset(400, 401),
        0,
        "the extra pixel is right and down"
    );
    assert_eq!(
        canvas_rect((8, 2)),
        film_exec::plan::Rect {
            x: 0,
            y: 0,
            w: 8,
            h: 2
        }
    );
}

// ===========================================================================
// Output pixels versus the picture in hand (SPEC C13)
// ===========================================================================

/// A quarter-size contact sheet is the same film frame, so a pan of eight output
/// pixels is two pixels there.
///
/// This is not a detail of the view. The IR names pan in output pixels, and
/// dividing it out anywhere other than where the picture's size is known would
/// make a preview a different film from a delivery — which SPEC C13 says is not a
/// convention a reviewer is trusted to uphold.
#[test]
fn a_pan_in_output_pixels_scales_with_the_view() {
    use film_exec::property::Property;
    let mut track = film_exec::TransformTrack::identity();
    track.pan_x = Property::constant(8.0);

    let full = track.at(film_ir::Frame(0), (400, 200), Scale::FULL);
    assert_eq!(full.pan.x, 8.0);

    let quarter = track.at(film_ir::Frame(0), (100, 50), Scale::new(1, 4).unwrap());
    assert_eq!(
        quarter.pan.x,
        8.0 * 0.25,
        "a quarter of the picture's width"
    );
}

/// And the picture really does land in the same place relative to its own size,
/// which is the point of the previous test. A bar at 80 of 400 panned by 40 is at
/// 120; the same bar at 20 of 100 panned by 10 is at 30. Same picture, same
/// fraction, one quarter of the pixels — which is SPEC C13 saying the preview and
/// the delivery are the same frames.
#[test]
fn the_same_pan_puts_the_picture_in_the_same_place_at_every_view() {
    let full_picture = bars(400, 200);
    let mut full = Transform::identity((400, 200));
    full.pan = Point { x: 40.0, y: 0.0 };
    let mut placed_full = Placed::new((400, 200));
    full.draw(&mut placed_full, &full_picture, (400, 200));
    assert_eq!(bar_edges(&placed_full.rgb, 400, 100)[0], 80 + 40);

    // The quarter-size version of the same picture: the same 20-pixel bar, a tenth
    // of the width rather than a fifth.
    let mut small = vec![0.25f32; 100 * 50 * 3];
    for y in 0..50usize {
        for x in 20..30usize {
            small[(y * 100 + x) * 3] = 1.0;
        }
    }
    let mut quarter = Transform::identity((100, 50));
    quarter.pan = Point { x: 10.0, y: 0.0 };
    let mut placed_quarter = Placed::new((100, 50));
    quarter.draw(&mut placed_quarter, &small, (100, 50));
    assert_eq!(bar_edges(&placed_quarter.rgb, 100, 25)[0], 20 + 10);
}
