# 0005 — libass rasterises our captions; we composite the result

- Status: accepted
- Date: 2025-10
- SPEC: §3, C13, C15
- Related: [0001](0001-self-written-compositor.md), [0004](0004-ffmpeg-as-codec.md)

## Context

Captions need text shaping, font fallback, kerning, bidi, and a real
typography model. Writing that is not a project. The available library is
libass, via ffmpeg's `ass` filter.

The obstacle: the libass shared object is statically linked into the 227 MB
static ffmpeg binary on this machine. There is no `libass-0.dll`, so **libass
cannot be FFI-bound here.** The obvious fallback — generate an ASS document and
let the `ass` filter composite the captions straight into the video stream —
violates C13 and C15 at once: the captions would be composited by a different
code path than the picture, so a preview and a delivery could disagree about
what a caption looks like, and the text would pass through a subsampled
boundary.

## Decision

Use ffmpeg's `ass` filter as a **text rasterisation service** and nothing more.
It renders caption text to a transparent RGBA overlay; the compositor we own
blends that overlay onto the canvas through the same path every other layer
takes.

```
CaptionCue -> ASS document -> ffmpeg `ass` -> RGBA overlay -> film-exec composite
```

The filter is invoked per interval, not per film, and the overlay is a picture
like any other. C13 holds structurally: there is no second compositing path, so
there is nothing for a preview to disagree with.

## Three options that fail silently

This is the part worth recording. Each of the three load-bearing options below,
if omitted, produces **exit code 0 and a file with no captions on it.** None of
them errors. They were found by rendering and counting lit pixels, not by
reading documentation.

| Option | Where it must go | If it is wrong |
|---|---|---|
| `format=rgba` | **inside the input image description** | Putting it in `-vf` lets format negotiation re-negotiate and drop alpha again. The overlay comes back opaque or absent, silently. |
| `alpha=1` | filter options | Default is off. Without it the alpha channel is not produced. |
| Escaped drive-letter colons | the file path | `C:\...` on Windows — the colon terminates the path inside the filter parser. |

**All three are load-bearing and all three fail silently.** A caption system that
can silently produce no captions is not a caption system, so each is pinned by a
test that counts lit pixels in the rendered overlay rather than by checking that
a command line was assembled.

## Consequences

**Caption overhead is 1.9%–3.1% of the render, and does not grow with cue
count.** The ASS document is built once; the rasterisation is per-interval, and
the composite is an ordinary blend. Cost scales with the pixels the text covers,
not with how many cues the film has.

**Cue timing is rebased by `frame_origin`.** A preview of `[60, 84)` is handed a
caption whose document timecode is `0:00:02.50`, and if it were drawn at the
document's time it would land on the window's *last* frame — the right number of
frames with the text in the wrong place. This is the same class of bug as the
gate's window origin ([0002](0002-pull-based-constant-memory.md) records the
memory analogue), and it is pinned by
`a_window_rebases_its_cues_so_a_caption_is_not_drawn_a_frames_early` before any
pixel exists.

### A libass defect we report and do not work around

`CaptionStyle.color` carries a colour and an alpha byte. **libass does not
honour the alpha byte of the primary colour.** Measured: `&H00`, `&H7F` and
`&HFF` primary colours all render fully opaque — 1255, 1255 and 1180 lit pixels
respectively. `#FFFFFF00` and `#FFFFFFFF` produce identical pictures. Only the
outline byte is obeyed.

The honest responses are to report it and leave the field in place, or to delete
the field. We keep it and report it, because the value is still meaningful to
anything that reads the IR, and because inventing a workaround (splitting the
alpha into the outline) would produce a caption that lies about its own style.
Until it is fixed, an agent wanting translucent caption text should use a
back-colour box, which does work — `a_back_colour_with_alpha_draws_a_box_and_one_without_does_not`
pins that path.
