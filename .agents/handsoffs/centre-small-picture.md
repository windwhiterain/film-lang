# Handoff: centring a picture smaller than its canvas

**Branch** `feat/centre-small`, worktree `C:/resource/film-lang/.worktrees/centre`.
**Not merged, and must not be merged as it stands.** Main is green at 602. Five
tests in `crates/film-exec/tests/geometry.rs` are red, and the model below is the
right one but only half-validated. Read all of this before changing anything.

## The decision

The superior chose **centring** over the pivot-anchored placement: a picture
smaller than its canvas belongs in the middle of it, not against an edge. The
recorded disagreement was that `bbox` centred the scaled content while
`preimage` scaled about the pivot and treated the pivot's own *source* coordinate
as its canvas coordinate — differing by `(1 - s) * pivot`, zero when the scale is
one and the picture fills the canvas, which is why nearly every geometry fixture
could not see it.

## The model this branch settles on

**The pivot is the transform's fixed point, pinned to the canvas centre plus the
pan. The content's box is derived from the pivot, not the other way round.**

`preimage` measures the canvas point from a new continuous `Placement::centre`
(= canvas centre + pan). `place` then places the box so the content's origin
sits at that anchor, offset by the pivot:

```
left = round(centre.x - pivot.x * scale.x)      // scale, no rotation
left = centred_offset(canvas.0, bbox_width) + round(pan.x)   // rotation
```

Two consequences, both of them the point:

- **With the default pivot — the content's own centre — the picture is centred.**
  So the superior's ruling holds without being a special case. *Centring is what
  you get for not saying otherwise, not a rule that overrides what you did say.*
- **A named pivot moves the content**, which is the only sensible meaning of
  naming one, and the box moves with it so `bbox` stays truthful.

For a rotation the box is the rotated rectangle, its centre is the content's own
centre, and the two branches coincide; that is the one case where a rotation
ignores the pivot, and `numeric::Finish` already encodes it.

### The intermediate model was wrong, and why it is worth recording

The first attempt anchored `preimage` on the **box's** centre and left the box
centred. That satisfies the ruling in the default case and is wrong in general:
for a 400-wide picture at 2.0 with `pivot = (0, 0)`, the mapping put the content
at `200..1000` while `bbox` still reported `-200..600`. Because `region` is
derived from the box, the draw loop stopped at column 600 — **a named pivot
silently cropped 40% of the picture off the right.** A model that satisfies the
ruling only in its default case is not the ruling; it is a narrower bug.

`centre` is a field rather than a recomputation from `bbox` for the same reason
one layer down: the box is integral, so anchoring on it quantised every pan to
whole output pixels and `a_half_pixel_pan_lands_between_two_pixels` went from
0.0625 to 0.0. Sub-pixel drift is most of what makes a move look smooth.

## What is verified

`crates/film-exec/tests/geom_coverage.rs`, 7 tests, all passing:

- `a_picture_smaller_than_its_canvas_is_centred_at_every_scale` — margins are
  symmetric and the **drawn** content's centre is the canvas centre, at scales
  0.5 / 0.75 / 1.0 / 1.25 / 1.5 / 2.0. A 4x2 picture on an 8x4 canvas draws from
  column 2 — the box — not column 1, the corner.
- `an_evenly_scaled_picture_is_drawn_exactly_where_the_box_says_it_is` — at even
  scales the mask equals the box on every edge and `covered` is its area.
- `a_smaller_picture_is_drawn_from_the_centred_column_not_the_corner` — the
  number, by name.
- `the_region_is_the_box_grown_by_one_and_clipped`,
  `the_region_bounds_the_pixels_the_draw_wrote` — the box still bounds what was
  written, which is the invariant that makes `bbox` safe to read.

`a_half_pixel_pan_lands_between_two_pixels` and `the_edge_clamps_rather_than_wrapping`
pass again.

## What is left — five red tests, each needing re-derivation

Do not paste the new numbers in. Each states a real property about the old
anchor; re-derive what it *means* under the model above, and where the old
expectation encoded the old model, say so in the test's own message.

1. `a_named_pivot_is_the_pivot_that_is_used` (`geometry.rs:582`) — `drawn.bbox.x`
   is now **200**, was −200. **This one is nearly done and the fix makes the test
   stronger.** The test's claim is that naming the origin moves the picture by
   `(1 - s) * centre` = 400 pixels for 2.0 on a 400-wide picture. Under the model:
   centred pivot gives `200 - 200*2 = -200`; named origin gives `200 - 0 = 200`.
   Assert **both** and their 400-pixel difference — the old assertion pinned one
   model's answer and the difference is the actual claim.

2. `a_crop_window_is_the_first_thing_that_happens` (`:375`) — bar edge is now
   **80**, was 60, and 80 is the *source* position, which does not match the
   derived `centre.x + 2 * (80 - 100) = 160`. **Work this one out from the `bars`
   fixture before changing anything** — either the fixture's bars are not where
   the test's comment says, or `bar_edges` reads a different row than the comment
   implies, and the expected value cannot be derived until that is settled.

3. `a_rotation_turns_counter_clockwise_about_the_pivot` (`:509`) — got
   `[(1, 3)]`, want `[(1, 2)]`: one column wider. The test's prose says *bottom-left
   of the box* while the old expectation was the middle-left; that mismatch was
   there before this branch and resolving it is part of the job.

4. `a_rotations_vacated_corner_is_left_uncovered` (`:447`) — "the picture's
   centre, which is the pivot, is not there". Under centring a rotated layer's
   centre **is** covered, which is correct; the old assertion encoded the
   corner-painting behaviour. The test's real claim is that the *vacated corner*
   is uncovered — re-point it there and make sure the corner it names is the one
   that rotation actually vacates for its angle.

5. `a_rotation_composites_over_what_is_beneath_it` (`:482`) — `assert_ne!` failing
   with `left: 0.75, right: 0.75`: two **different** quantities that happened to
   be equal. Identify which two and assert the one the test means.

## The trap, restated

`bbox` and the coverage mask are not interchangeable in general:

- `bbox` is **even-ized**: a 6x3 content reports a 6x2 box, and
  `numeric::even_pixel` never returns less than 2, so a 1-pixel content at scale
  0.5 reports a 2-pixel box whose centre is *not* the content's centre.
- `bbox` is **integral**: a half-pixel pan puts the content between two columns.

So "mask == box at every scale" is **not** available — an earlier attempt failed
at scale 1.5 for exactly this reason. The invariant that does hold at every scale
is symmetry, which is what the centring test asserts.

## Housekeeping

`Placement::pan` was removed: it was read only by `preimage`, and the pan now
travels in `centre` and in the box. A duplicated doc comment on
`Transform::draw` (an artefact of an earlier edit) was removed too. The `Drawn`
doc comment now states which rectangle is authoritative about what.

