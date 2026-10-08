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

/// The invariant the decision settled: a picture smaller than its canvas is
/// **centred**, not placed against an edge.
///
/// This is deliberately not "the mask equals `bbox`". Those are two different
/// quantities. `bbox` is the **even-ized** box, so a content of 6x3 at scale
/// 1.5 reports a box of 6x2 — and no mapping anchored on the box can make a
/// mask the size of a 6x3 content. The two coincide only when the scale leaves
/// the size even, which is exactly why the old disagreement was invisible in
/// almost every fixture: at scale one, on a picture the size of its canvas, they
/// were the same rectangle twice.
///
/// What must hold at every scale is **symmetry**: as much margin on the left as
/// on the right, and as much above as below. That is what "centred" means, and
/// it is what the old pivot-anchored mapping broke.
#[test]
fn a_picture_smaller_than_its_canvas_is_centred_at_every_scale() {
    // 4x2 on 8x4: smaller on both axes, small enough that centring is a question
    // rather than a fill. Scale 1.0 is included because it is the one case where
    // the two old models agreed; 1.5 is included because the even-ized box and
    // the true content differ there.
    for scale in [0.5f32, 0.75, 1.0, 1.25, 1.5, 2.0] {
        let (placed, drawn) = draw((4, 2), (8, 4), 0.0, scale);
        let columns: Vec<u32> = all_runs(&placed, 4)
            .iter()
            .filter(|(_, c)| !c.is_empty())
            .flat_map(|(_, c)| c.iter().copied())
            .flat_map(|(from, to)| from..=to)
            .collect();
        assert!(
            !columns.is_empty(),
            "at scale {scale}: nothing was drawn at all, which is not centring"
        );

        let left_margin = *columns.first().expect("non-empty");
        let right_margin = 8 - (columns.last().expect("non-empty") + 1);
        assert_eq!(
            left_margin, right_margin,
            "at scale {scale}: {left_margin} column(s) of margin on the left and \
             {right_margin} on the right of the 8-wide canvas, so the content is not \
             centred (drawn {columns:?}, box {:?})",
            drawn.bbox
        );

        // The **drawn** content, not `bbox`. The box is even-ized, and
        // `numeric::even_pixel` never returns less than 2, so a content one pixel
        // tall at scale 0.5 reports a box two pixels tall and the box's centre is
        // not the content's. Symmetry above is the claim; this is the same claim
        // stated as a position, and it is the one a caller can act on.
        let content_centre = (*columns.first().expect("non-empty") as f32
            + *columns.last().expect("non-empty") as f32
            + 1.0)
            / 2.0;
        assert_eq!(
            content_centre, 4.0,
            "at scale {scale}: the drawn content's centre is at {content_centre} on an \
             8-wide canvas, so it is not centred (box {:?})",
            drawn.bbox
        );
    }
}

/// At the scales where the even-ized box and the true content are the same
/// rectangle, the mask and the box must agree exactly — every edge, not just the
/// first.
///
/// This is the case the whole disagreement was hiding behind, and it is the one
/// where a caller reading `bbox` to reason about coverage gets the truth.
#[test]
fn an_evenly_scaled_picture_is_drawn_exactly_where_the_box_says_it_is() {
    for scale in [1.0f32, 2.0] {
        let (placed, drawn) = draw((4, 2), (8, 4), 0.0, scale);
        let runs = all_runs(&placed, 4);
        let columns: Vec<u32> = runs
            .iter()
            .filter(|(_, c)| !c.is_empty())
            .flat_map(|(_, c)| c.iter().copied())
            .flat_map(|(from, to)| from..=to)
            .collect();
        let rows: Vec<u32> = runs
            .iter()
            .filter(|(_, c)| !c.is_empty())
            .map(|(r, _)| *r)
            .collect();

        assert_eq!(
            columns.first().copied(),
            Some(drawn.bbox.x as u32),
            "at scale {scale}: drawn from column {:?} while the box says {}",
            columns.first(),
            drawn.bbox.x
        );
        assert_eq!(
            columns.last().copied().map(|c| c + 1),
            Some((drawn.bbox.x as u32) + drawn.bbox.w),
            "at scale {scale}: the last drawn column does not reach the box's right \
             edge, so the mask is narrower than the box that reports it"
        );
        assert_eq!(
            rows.first().copied(),
            Some(drawn.bbox.y as u32),
            "at scale {scale}: drawn from row {:?} while the box says {}",
            rows.first(),
            drawn.bbox.y
        );
        assert_eq!(
            rows.last().copied().map(|r| r + 1),
            Some((drawn.bbox.y as u32) + drawn.bbox.h),
            "at scale {scale}: the last drawn row does not reach the box's bottom edge"
        );
        assert_eq!(
            drawn.covered,
            (drawn.bbox.w * drawn.bbox.h) as u64,
            "at scale {scale}: covered count is not the box's area, so something \
             inside the box is being left uncovered"
        );
    }
}

/// A picture smaller than its canvas is centred, not placed in a corner.
///
/// This is the specific behaviour the decision settled, and it is the shape a
/// viewer would call broken: a 4x2 clip in an 8x4 frame is a letterbox, and
/// nothing in this project should paint it against the top-left corner.
#[test]
fn a_picture_smaller_than_its_canvas_is_centred() {
    let (placed, drawn) = draw((4, 2), (8, 4), 0.0, 1.0);
    let runs = all_runs(&placed, 4);
    let first = runs
        .iter()
        .flat_map(|(_, columns)| columns.iter().copied())
        .map(|(from, _)| from)
        .min()
        .expect("something is drawn");
    assert_eq!(
        (first, drawn.bbox.x),
        (2, 2),
        "a 4x2 picture on an 8x4 canvas has 2 columns of margin on each side, so \
         it must be drawn from column 2; the box says 2 and the draw must agree"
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
