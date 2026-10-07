# Gate window: a range render, gated in programme time

Defect 1 of the batch in SPEC §8 (`区间渲染让门的时间码静默全错`). Measured before
and after, on a real `film_exec::render_to_file` range render. Every number
below is asserted by `crates/film-gate/tests/gate_window.rs`.

## The defect, reachable today

`film-lang gate --output <file>` takes **any** file. `gates.rs` assumed the file
starts at timeline frame 0, so a windowed render had every reported frame
shifted by the window's start — legal-looking, correctly formatted, exit 0.

`film-lang look draft` already reports the number it used as `frame_origin` and
told the agent in prose to add it to every timecode by hand:

```json
"frame_origin": 6,
"note": "this file starts at `frame_origin`, not at zero: the quality gates
report timecodes from the start of the file they are given, so add
`frame_origin` to any finding before quoting it as a timecode in the film"
```

That note is the defect written down. It hands the arithmetic to the reader, and
it is wrong whenever the reader forgets. `GateOptions::frame_origin` moves the
arithmetic into the gate.

`look draft` also marks its output `"gateable": false`. Nothing enforces that —
`gate` is a separate invocation with no state — so the defect is reachable.

## Fixture

White / black / white, 24 frames each at timeline 0, 24, 48, 24 fps. The black
run occupies frames 24..48 and lies **entirely inside** the window rendered
(`Frame(12)..Frame(60)`), so the comparison below is a comparison and not a
coincidence: a fault the window's edges clipped would have no single correct
frame to compare against.

## Measured

| gate | file | `frame_origin` | reported `at` | message said |
|---|---|---|---|---|
| `black_frame` | full render `0..72` | `Frame(0)` | **`24`** | `1.00s into the programme` |
| `black_frame` | window `12..60` | **`Frame(12)`** | **`24`** | `1.00s into the programme` |
| `black_frame` | window `12..60` | **`Frame(0)`** | **`12`** | `0.50s into the programme` |
| `black_frame` | window `12..60` | — (before) | **`12`** | `0.50s into the programme` |

The third and fourth rows are the same input and the same answer: **the fault
moved 12 frames, which is the origin and nothing else.** The second row agrees
with the full render of the same region, which is the only definition of correct
here.

`cut_pop_gate`, cuts on frames 35 / 36 / 48 in a window starting at 36:

| `frame_origin` | cuts examined |
|---|---|
| `Frame(36)` | `36, 48` |
| `Frame(0)` | `35, 36, 48` |

A cut exactly on the window's first frame is inside; a cut exactly one frame
before is not. With the old code every cut was examined and every one was
analysed at a seek derived from its **timeline** frame, so a cut at 48 in a
window starting at 36 read 12 frames into a 24-frame file.

`caption_gate`, cues at frames 0..24 and 30..54:

| `frame_origin` | cues reported |
|---|---|
| `Frame(0)` | `0, 30` |
| `Frame(24)` | `30` |

The cue ending exactly on the window's first frame is not in the file, so
reporting it sent an agent to fix pixels nobody rendered.

## Whole-film behaviour is unchanged

`film-lang` gates a whole delivery render at `Frame(0)` with no config file. At
that origin every changed expression collapses to the one it replaced:

| gate | before | after, at `Frame(0)` |
|---|---|---|
| span gates | `Frame(fps.seconds_to_frames(span.start))` | `Frame(0 + fps.seconds_to_frames(span.start))` |
| span message | `span.start` | `frames_to_seconds(0 + seconds_to_frames(span.start))` |
| cut seek | `frames_to_seconds(cut.0)` | `frames_to_seconds(cut.0 - 0)` |
| cut skip | none | `cut < 0`, never true |
| caption skip | none | `at + dur <= 0`, never true for a valid film |

Pinned two ways in `gate_window.rs`: a hand-written list of every media gate's
finding for the whole-film render, and
`a_whole_film_findings_frame_is_the_expression_it_was_before_the_origin_existed`,
which recomputes the pre-existing expression from the detector's own output and
requires equality.

## Deliberately not rebased

`loudness_gate` and `av_drift_gate` measure whole-file properties and are
genuinely origin-independent: rebasing a window's loudness would mean inventing
the loudness of the part nobody rendered, and `av_drift` compares the durations
of the file's own two streams. Both say so in their doc comments so the next
reader does not go looking for a rebasing that is deliberately absent.

## Open — closed since

Both items below were open when this record was written and are now landed on
`rewrite/frame-compositor`.

**`film-lang gate --frame-origin <n>`** exists, and `look draft`'s note no longer
tells the reader to add the origin by hand — it names the flag and says the
findings already carry it. Plain integer frames only, deliberately: the value
originates as a number the previous command printed, and a second syntax for a
copied number is a second way to be quietly wrong. `run` gets no flag, because a
delivery render is `plan.delivery_range()` and the only possible value is 0.
Pinned in `crates/film-cli/tests/gate_frame_origin.rs`, including the negative
and non-integer cases, and mutation-verified: making a bad value fall back to
`Frame(0)` turns the test red.

**The `plan:` stage is not a gap.** This record inherited it from SPEC §8, and
it is wrong. The standalone `plan` and `render` commands were deleted when the
CLI was rewired onto `film-exec`, and `run --plan-only` replaced the former.
There is no `plan` command to mark. The vocabulary is `run:check`, `run:render`
and `run:gate`, documented on `CliError::stage()` in `crates/film-cli/src/out.rs`.

**Still open, and it is a design question rather than a bug:**
`look draft` marks its payload `"gateable": false`. Nothing enforces that —
`gate` is a separate invocation with no state — so the marker is advisory. It
was written when a windowed render *could not* be gated correctly. Now it can,
so the marker arguably contradicts the note beside it. Making it true would mean
carrying state between invocations, which is a larger decision than a flag.