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

## Open

`film-lang gate` has no way to receive the origin: `look draft` prints it, but
the two are separate invocations with nothing carried between them, so the CLI
gate stays at `Frame(0)` and a caller gating a window programmatically must set
`GateOptions::frame_origin` itself. A `--frame-origin` option was outside the
scope of this batch (SPEC §8 also lists `stage` missing `plan:`, likewise not
done) and is left as a follow-up.