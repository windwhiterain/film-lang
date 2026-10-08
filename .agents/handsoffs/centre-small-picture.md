# Handoff: centring a picture smaller than its canvas

**Branch** `feat/centre-small`, worktree `C:/resource/film-lang/.worktrees/centre`.
**Not merged.** Main is green at 602; this branch has 5 red tests in
`crates/film-exec/tests/geometry.rs` and they are listed below, one by one.

## The decision this implements

The superior chose **centring** over the pivot-anchored model: a picture smaller
than its canvas belongs in the middle of it, not against an edge. The recorded
disagreement was that `Drawn::bbox` centres the scaled content on the canvas while
`Placement::preimage` scaled about the pivot and treated the pivot's own *source*
coordinate as its canvas coordinate. The two differ by `(1 - s) * pivot`, which is
zero when the scale is one and the picture fills the canvas — which is why almost
every geometry fixture could not see it.

## What is done and verified

`preimage` now measures the canvas point from **`Placement::centre`**, a new
continuous field, rather than from `pivot + pan`. `centre` is the box's centre
**plus the fraction `place` dropped when it rounded the pan into the box**.

Verified by `crates/film-exec/tests/geom_coverage.rs` (7 pass):

- `a_picture_smaller_than_its_canvas_is_centred_at_every_scale` — margins are
  symmetric left/right and the box's own centre is the canvas centre, at scales
  0.5 / 0.75 / 1.0 / 1.25 / 1.5 / 2.0. A 4x2 picture on an 8x4 canvas is drawn
  from column 2, which is the box, not column 1, which was the corner.
- `an_evenly_scaled_picture_is_drawn_exactly_where_the_box_says_it_is` — at the
  scales where the even-ized box and the true content are the same rectangle, the
  mask equals the box on every edge and `covered` is the box's area.
- `a_smaller_picture_is_drawn_from_the_centred_column_not_the_corner` — the
  specific number, by name.

`a_half_pixel_pan_lands_between_two_pixels` and `the_edge_clamps_rather_than_wrapping`
also pass again. They broke on the first attempt: anchoring on the integer box
quantised every pan to whole output pixels and a half-pixel pan moved nothing.
The continuous `centre` is what fixed that, and it is why `centre` is a field
rather than a recomputation from `bbox`.

## What is left, and why each one moved

These five encoded the old model in their expectations. They are not wrong tests
that happen to fail — each states a real property, and under centring each states
it about the wrong anchor. **Re-derive them; do not paste the new numbers in.**

1. `a_named_pivot_is_the_pivot_that_is_used` (`geometry.rs:584`) — "bar 1 at 80
   doubled about the origin", now 360, was 160. Under the old model the pivot's
   source coordinate *was* its canvas coordinate, so a bar at source 80 with pivot
   (0,0) and scale 2 landed at 160. Under centring the content is centred and the
   pivot is where scaling happens *within* the content, so the bar lands at
   `box_centre + 2 * (80 - 0)`. **The test's name is the claim to preserve**: the
   named pivot must still decide where inside the content the anchor is. Rewrite
   the expectation so it demonstrates that under the new placement, rather than
   asserting the old canvas coordinate.

2. `a_crop_window_is_the_first_thing_that_happens` (`:375`) — "doubled about the
   window's centre, not 80 * 2", now 80, was 60. Same shape: the message already
   says what property is wanted; the number is the old placement's.

3. `a_rotation_turns_counter_clockwise_about_the_pivot` (`:509`) — "one lit pixel,
   bottom-left of the box", got `[(1, 3)]`, want `[(1, 2)]`. Note the test's prose
   says *bottom-left* while the old expectation was the middle-left; that mismatch
   is itself worth resolving while re-deriving.

4. `a_rotations_vacated_corner_is_left_uncovered` (`:447`) — "the picture's
   centre, which is the pivot, is not there". A rotation now turns about the canvas
   centre, so the centre *is* covered and the vacated corner is a different place.
   The test's real claim is that a rotation leaves its vacated corner uncovered;
   re-point it at the corner rather than at the centre.

5. `a_rotation_composites_over_what_is_beneath_it` (`:482`) — "and the picture is
   not a no-op", `left: 0.75, right: 0.75` on an `assert_ne!`. Two *different*
   quantities that happened to be equal before. Find out which two and assert the
   one the test means.

## The trap

`bbox` and the coverage mask are **not** interchangeable in general, and two
structural reasons are why, both now in the `Drawn` doc comment:

- `bbox` is **even-ized**: a 6x3 content reports a 6x2 box.
- `bbox` is **integral**: a half-pixel pan puts the content between two columns
  and no integer rectangle can be where it is.

So the strong "mask == box at every scale" test is **not** available, and an
earlier attempt at it failed at scale 1.5 for exactly this reason. The invariant
that does hold at every scale is symmetry, which is what the centring test asserts.

## Housekeeping

`Placement::pan` was removed — it was read only by `preimage`, which no longer
needs it, and the pan now travels in `centre` and in the box. A duplicated doc
comment on `Transform::draw` (an artefact of an earlier edit) was removed too.
