# 0002 — The kernel pulls frames, so memory is independent of film length

- Status: accepted
- Date: 2025-10
- SPEC: §6 (complexity), C12 *(retired — superseded by this record)*, C1

## Context

The filtergraph path was push-based in the worst way: ffmpeg was given the whole
timeline and asked to hold every input open and every chain resident. Peak memory
was measured, not guessed, and it fit a line:

```
peak ≈ 300 MB + 5 MB × chains
```

A 4-minute contest film with 43 dissolves rendered in **7813 MB**.

The number is the point, not the exact slope. We then made a mistake worth
recording: the original design applied a peak-memory *budget* to the **number of
chains**, and that budget was wrong by a factor of three, because the chains the
document declared were not the chains the process built. A budget that was
computed from fiction is worse than no budget — it passes or fails at random
depending on how the film's structure happened to relate to how ffmpeg happened
to schedule.

## Decision

`film_exec::Renderer::render(Range<Frame>)` is a **pull** interface. For each
frame it asks the schedule which layers are live, decodes or reuses the frames
those layers need, composites, and hands the result to the caller. Nothing
accumulates across frames. The decoder pool is bounded (`OVERLAY_BACKLOG = 2`),
so a 3200-frame film opens no more decoders than a 20-frame one.

The consequence is that the peak is a function of the **widest simultaneous
layer stack**, not of the programme length — and the programme length stops being
a variable at all.

## The measurement

200 frames versus 3200 frames of the same film, same machine, release build:

| Programme | Peak working set |
|---|---|
| 200 frames | 5.6 MB |
| 3200 frames | 5.6 MB (within 0.1 MB) |
| old renderer, 4-minute film | 7813 MB |

The 16× increase in length cost 0.1 MB. That is the claim, and it is now a test:
`crates/film-exec/tests/memory.rs` renders in a child process and asserts both
the slope and an absolute ceiling.

### The test had no teeth, and that mattered

The first version of that test asserted only the difference between a short and
a long film. It passed, and it was worthless: removing the bounded decoder queue
entirely raised peak memory to 297 MB — 52× worse — while barely moving the
short-versus-long difference, because the growth was constant overhead rather
than per-frame growth. **A test that only checks a difference cannot detect a
regression that is equally bad at both ends.** The test now asserts the slope
(under 24 MB across a 16× length change) *and* an absolute ceiling (under
64 MB), because a regression has to be caught whichever shape it takes.

## Consequences

**`PEAK_BUDGET_MB` is gone.** There is no budget to apply, so there is no
fiction to be wrong by three times. Memory is O(layers), as SPEC §6 states, and
the statement is measured rather than asserted.

**Parallelism had to preserve this.** The compositor is now split across cores by
row band, and the encoder's write boundary is banded on the same split
(`MIN_ROWS_PER_BAND = 8`, derived by scanning: 12 rows is already correct on one
band, 16 rows is not). Measured at 1 → 20 workers, working set goes 6.5 → 7.2 MB
— stacks, not frames. The parallelism is proven bit-identical by comparing
`f32::to_bits()` element by element against the single-worker render, and a
fractional-coordinate film (pan + scale + 23.5° rotation + grade + 12-frame
dissolve) is pinned by two hashes so a change in either path shows up as a
changed number rather than as a shrug.

**The memory test is pinned to one worker deliberately.** `Threads::one()` in the
child, and the smallest of three runs, because this machine has intermittent
desktop contention and a parallel-arm memory figure measures the scheduler as
much as the kernel. The sequential baseline is the stable line; the parallel
figure is a separate, separately-reported number.
