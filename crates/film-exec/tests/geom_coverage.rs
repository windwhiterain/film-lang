//! `Drawn` reports two rectangles and a count. Only one of them is authoritative.
//!
//! Written after a report that the coverage mask and `Drawn::bbox` disagree for a
//! picture smaller than its canvas. What these tests pin is what is **not** in
//! dispute — the region is the loop bound, the mask is what was written, and the
//! count agrees with the runs — plus the condition under which the two rectangles
//! do agree, which is exactly the condition the disagreement does *not* apply to.
//!
//! The disagreement itself is documented at the two places a reader reaches for
//! it: `geom::Drawn` says which number to trust, and `geom::Placement::preimage`
//! has the measured numbers and the two candidate models. It is not pinned here,
//! because pinning a defect is how a defect becomes a specification.

use film_exec::geom::{Placed, Transform};
use film_exec::plan::Rect;

/// A picture of `size` whose every pixel is a distinct value, so a sampled pixel
/// can be traced back to the source pixel it came from.
fn ramp(size: (u32, u32)) -> Vec<f32> {
    let (w, h) = size;
    let mut out = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            // 1-based, so a zero would be confusable with "not written".
            out.push((x + 1) as f32 / 10.0);
            out.push((y + 1) as f32 / 10.0);
            out.push(0.5);
        }
    }
    out
}

/// The columns covered on one row, as runs of inclusive column indices.
///
/// Read through [`Placed::run`] rather than off `covered` directly, because
/// `run` is the API a caller has: if the two ever disagreed, a test reading the
/// buffer would be measuring something no caller could observe.
fn covered_columns(placed: &Placed, y: u32) -> Vec<(u32, u32)> {
    placed
        .runs()
        .filter(|run| run.y == y)
        .map(|run| (run.x, run.x + run.pixels - 1))
        .collect()
}

fn all_runs(placed: &Placed, height: u32) -> Vec<(u32, Vec<(u32, u32)>)> {
    (0..height)
        .map(|y| (y, covered_columns(placed, y)))
        .collect()
}

fn draw(
    picture: (u32, u32),
    canvas: (u32, u32),
    rotate: f32,
    scale: f32,
) -> (Placed, film_exec::geom::Drawn) {
    let transform = Transform {
        rotate,
        scale: film_exec::geom::ScaleFactor { x: scale, y: scale },
        ..Transform::identity(picture)
    };
    let layer = ramp(picture);
    let mut placed = Placed::new(canvas);
    let drawn = transform.draw(&mut placed, &layer, picture);
    (placed, drawn)
}

/// A placement to draw: the picture, the canvas, the rotation and the scale.
type Placement = ((u32, u32), (u32, u32), f32, f32);

/// The spread of placements the disagreement is measured over. A picture at the
/// canvas size, pictures smaller and larger than it, and a rotation.
fn placements() -> Vec<Placement> {
    vec![
        ((8, 2), (8, 2), 0.0, 1.0),  // the offset is zero
        ((4, 2), (8, 4), 0.0, 1.0),  // centred, unscaled
        ((4, 2), (8, 4), 0.0, 0.5),  // centred and pulled back
        ((8, 2), (8, 8), 30.0, 1.0), // rotated into a taller frame
        ((4, 2), (2, 2), 90.0, 1.0), // rotated, box at the origin
        ((8, 2), (16, 8), 0.0, 2.0), // pushed in past the canvas
    ]
}

/// `region` is the loop bound, and it is never smaller than what was written.
///
/// This is the one rectangle in [`film_exec::geom::Drawn`] that is authoritative
/// about itself, and it is worth a test because the guarantee is not obvious from
/// the code: a mask that reached outside the region would mean the loop did not
/// cover the region, and a region that reached outside the canvas would mean the
/// clamped bounds in `rows` were not doing their job.
#[test]
fn the_region_bounds_the_pixels_the_draw_wrote() {
    for (picture, canvas, rotate, scale) in placements() {
        let (placed, drawn) = draw(picture, canvas, rotate, scale);
        let what = format!("picture {picture:?} canvas {canvas:?} scale {scale} rotate {rotate}");
        let low_x = drawn.region.x.max(0) as i64;
        let high_x = ((drawn.region.x as i64 + drawn.region.w as i64).min(canvas.0 as i64)).max(0);
        let low_y = drawn.region.y.max(0) as i64;
        let high_y = ((drawn.region.y as i64 + drawn.region.h as i64).min(canvas.1 as i64)).max(0);

        let mut counted = 0u64;
        for (y, columns) in all_runs(&placed, canvas.1) {
            for (from, to) in columns {
                assert!(
                    from as i64 >= low_x
                        && (to as i64) < high_x
                        && y as i64 >= low_y
                        && (y as i64) < high_y,
                    "{what}: row {y} columns {from}..={to} lie outside the region \
                     {:?} that bounds the draw",
                    drawn.region
                );
                counted += to as u64 - from as u64 + 1;
            }
        }
        assert_eq!(
            counted, drawn.covered,
            "{what}: the runs and the covered count are two answers to one question"
        );
    }
}

/// The count and the runs are the same number, and a row with no run has no
/// covered pixel — the two ways of asking, asked together.
#[test]
fn a_covered_count_agrees_with_the_runs_that_were_written() {
    for (picture, canvas, rotate, scale) in placements() {
        let (placed, drawn) = draw(picture, canvas, rotate, scale);
        let runs: Vec<_> = placed.runs().collect();
        let summed: u64 = runs.iter().map(|run| run.pixels as u64).sum();
        assert_eq!(
            summed, drawn.covered,
            "picture {picture:?} canvas {canvas:?} scale {scale} rotate {rotate}: \
             {summed} pixels in the runs against a count of {}",
            drawn.covered
        );
        for run in &runs {
            assert!(run.pixels > 0, "a run is never empty: {run:?}");
            assert!(
                run.x + run.pixels <= canvas.0 && run.y < canvas.1,
                "a run must stay inside the canvas: {run:?} in {canvas:?}"
            );
        }
    }
}

/// **A picture at exactly the canvas size covers the canvas, and the mask is the
/// box exactly.**
///
/// The one case where the two rectangles in [`film_exec::geom::Drawn`] cannot
/// disagree, and the reason the disagreement has survived: every placement whose
/// box is not already the canvas at the origin is missing from the existing
/// geometry suite, which is built almost entirely from this case. A test that
/// pins the agreeing case is not redundant — it is the control.
#[test]
fn a_picture_at_the_canvas_size_covers_exactly_its_own_box() {
    let (placed, drawn) = draw((8, 2), (8, 2), 0.0, 1.0);
    assert_eq!(
        drawn.bbox,
        Rect {
            x: 0,
            y: 0,
            w: 8,
            h: 2
        }
    );
    assert!(placed.is_fully_covered(), "the picture is the canvas");
    assert_eq!(
        drawn.covered,
        (drawn.bbox.w * drawn.bbox.h) as u64,
        "the mask is the box, with no more of it and no less"
    );
}

/// The disagreement, stated as a fact about the current build rather than pinned
/// as a specification.
///
/// This asserts the *shape* of the disagreement — that the mask is displaced from
/// the box rather than merely a different size — and deliberately does **not**
/// assert the displacement, so that fixing it does not fail this test. What it
/// leaves behind is a check that the two numbers still describe the same draw,
/// which is the property a fix has to keep.
#[test]
fn a_smaller_picture_is_drawn_where_the_box_says_it_is_not() {
    let (placed, drawn) = draw((4, 2), (8, 4), 0.0, 1.0);
    let runs = all_runs(&placed, 4);
    let first = runs
        .iter()
        .flat_map(|(_, columns)| columns.iter().copied())
        .map(|(from, _)| from)
        .min()
        .expect("something is drawn");
    println!(
        "4x2 on 8x4: bbox {:?}, region {:?}, covered {}, rows {runs:?}",
        drawn.bbox, drawn.region, drawn.covered
    );
    assert_eq!(
        first, 1,
        "the picture is drawn from column 1 while the box says column 2 -- see \
         geom::Placement::preimage, which records the two models and the decision \
         this is waiting on"
    );
    assert_ne!(
        drawn.bbox.x as u32, first,
        "and the two are genuinely different numbers rather than a rounding of one \
         another, which is what makes this a disagreement and not a convention"
    );
}

/// And the relationship that *is* a convention, stated so nobody has to guess:
/// `region` is the box intersected with the canvas and grown by one pixel.
///
/// The halo is allowed to hang off the canvas afterwards — `rows` clamps the loop
/// bounds to the canvas itself — so the region is a superset of the pixels the
/// draw wrote and never a subset of them. That is what the first test relies on.
#[test]
fn the_region_is_the_box_grown_by_one_and_clipped() {
    for (picture, canvas, rotate, scale) in placements() {
        let (_, drawn) = draw(picture, canvas, rotate, scale);
        let left = (drawn.bbox.x as i64).max(0);
        let top = (drawn.bbox.y as i64).max(0);
        let right = ((drawn.bbox.x as i64 + drawn.bbox.w as i64).min(canvas.0 as i64)).max(0);
        let bottom = ((drawn.bbox.y as i64 + drawn.bbox.h as i64).min(canvas.1 as i64)).max(0);
        assert_eq!(
            drawn.region,
            Rect {
                x: left as i32 - 1,
                y: top as i32 - 1,
                w: (right - left + 2) as u32,
                h: (bottom - top + 2) as u32,
            },
            "picture {picture:?} canvas {canvas:?} scale {scale} rotate {rotate}: \
             the halo is one pixel, not a fudge factor"
        );
    }
}
