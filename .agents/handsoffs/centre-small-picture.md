# Handoff: centring a picture smaller than its canvas

**Branch** `feat/centre-small`, worktree `C:/resource/film-lang/.worktrees/centre`.
**Not merged, and must not be merged as it stands.** The model below is settled and
`geometry.rs` is 23/23, but the mutation checks have not been run, so nothing here
has been shown to *pin* rather than merely to agree. Read all of this before
changing anything.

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

## Re-derived: the five tests, and one bug the tests were hiding

All five are now re-derived and `crates/film-exec/tests/geometry.rs` is 23/23.
What each turned out to mean, and the one that was not what its comment said:

1. **`a_named_pivot_is_the_pivot_that_is_used`** — the claim was always a
   *displacement*, and it is now asserted as one: both placements are built, and
   the test asserts their box origins differ by `scale * centre = 400`. Naming
   the origin puts the bar at 360; the default pivot puts it at −40, off the
   canvas. Asserting one model's absolute answer was the weaker test all along.

2. **`a_crop_window_is_the_first_thing_that_happens`** — the handoff recorded the
   edge at **80** and flagged it as not matching `centre.x + 2 * (80 - 100) = 160`.
   The closed form was right and the handoff's number was stale: it had been read
   before the stride fix. It is 160, and `preimage(160.5, 50.5) = (80.25, 25.25)`
   confirms the pixel reads the source bar it is supposed to.

3. **`a_rotation_turns_counter_clockwise_about_the_pivot`** — `[(1, 3)]`, and the
   old `[(1, 2)]` was one row short because the pivot's *image* is the canvas
   centre `(2, 2)`, not the pivot's own coordinate `(2, 1)`. The prose's "bottom-left
   of the box" was right all along and the old expectation contradicted it; the
   expectation is what moved. Pixel `(1, 2)` reads 0.5 — the half-covered boundary,
   excluded by the existing `> 0.5` threshold.

4. **`a_rotations_vacated_corner_is_left_uncovered`** — the corner assertion was
   right; the *second* one was sampling the wrong pixel. It asked for coverage at
   `(4, 1)`, which was the pivot's **source** centre, and under this model the
   pivot's image is the canvas centre `(4, 4)`. Re-pointed there. Re-derived in the
   comment: `(0, 7)` misses because its footprint spans `−1.46 .. −0.10`
   horizontally, off the left of the picture — not below it, which is what the old
   arithmetic said.

5. **`a_rotation_composites_over_what_is_beneath_it`** — `canvas[3 * 8 * 3]` is
   pixel `(3, 0)`, and row 0 of an 8x8 canvas is **outside** the 8x6 box entirely.
   The assertion was reading an unpainted pixel while claiming to assert "painted".
   Re-pointed to `(4, 4)`, inside the box and covered.

### The bug the stride fix exposed

`the_composition_order_is_crop_then_rotate` lit two pixels with `picture[0]` and
`picture[4 * 3]`, commenting them as source `(0, 0)` and `(3, 1)`. On a **four-wide**
picture `4 * 3` is the first pixel of row 1 — source `(0, 1)`, not `(3, 1)`. Fixed
with a `light(picture, width, x, y)` helper that takes coordinates.

The precise consequence, measured rather than assumed: on the **corrected** code the
old fixture yields `lit = [(0, 1), (1, 1)]` against the test's own expectation
`[(0, 1)]`, so it did not satisfy the test it was written for. It passed before the
stride fix only because `(1, 1)` read the wrong row of the plane and so missed the
second lit pixel. In other words the fixture error and the stride error had been
cancelling: **each was hiding the other**, and fixing the stride is what exposed it.
The corrected fixture passes on the corrected code with the value the test always
asserted.

Counterfactual, re-derived: rotate-first puts the lit pixels at `(0, 2)` and `(1, −1)`,
one below and one above a 2x2 canvas, so that result is entirely dark. That is a
stronger claim than the old "the top-left 2x2 contains neither", which did not say
what the other order *produced*.

## Mutation results — what each check actually proves

Six mutations, applied and reverted one at a time. What each one pins:

| Mutation | Caught by | Untouched |
|---|---|---|
| `left`/`top` always centred (the abandoned model) | `a_named_pivot_is_the_pivot_that_is_used` | `geom_coverage` 7 green |
| `left`/`top` always pivot-anchored, rotation included | `a_rotation_names_its_output_size`, `an_oblique_…` | rest green |
| `preimage` anchored on `pivot` instead of `centre` | 3 of `geom_coverage`'s centring tests | rest green |
| `Sampler::row` stride = window width (the pre-fix bug) | `a_crop_window_is_the_first_thing_that_happens` | rest green |
| `source` ignores `self.window` (crop dropped) | `a_window_outside_the_picture_draws_nothing`, `the_composition_order_is_crop_then_rotate` | rest green |
| skip the zero-size early return | **nothing** — no test covers it | — |

The last row is a real gap, not a mutation worth chasing: `place` returns `None` for a
window holding nothing, and the guard that decides it has no test of its own. It is
reachable only through a window of zero size, which `numeric::even_pixel` never
returns, so it is currently unreachable rather than untested-and-wrong. Recorded in
SPEC §8.5.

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

