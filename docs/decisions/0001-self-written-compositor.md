# 0001 — We composite the picture ourselves; FFmpeg never evaluates geometry

- Status: accepted
- Date: 2025-10
- Supersedes: the filtergraph compiler in `crates/film-render`, deleted on `rewrite/frame-compositor`
- SPEC: §3 (FFmpeg degrades to codec), §4 (IR shape), C1, C2, C13

## Context

The first version of this project compiled an IR document into one deterministic
FFmpeg `-filter_complex` string and ran it. That is a genuinely elegant idea, and
it fails here for a specific, measurable reason: **the only way to ask FFmpeg to
animate a property over time is to hand it a string expression, and its expression
evaluator is not a product feature.** It is an implementation detail with no
versioning policy, no determinism guarantee, and hard limits that fail silently.

We went looking for those limits before deciding, and the answers decided it.

## The probes

Every row was measured on the ffmpeg build this project supports
(9.0.2, static, on `PATH`), not read from documentation.

| Probe | Result | Consequence |
|---|---|---|
| `scale=w='105+(n<20)*0':h=...` over 20 frames | every frame renders at width 105 | **`n` is frozen.** The frame counter never advances inside `scale`. |
| `scale=w='100+(t*24)':h=...` | every frame renders at width 100 | **`t` is frozen too.** Time does not advance. |
| Expression nesting depth | 98 levels before failure; ~110 nodes when flattened | A long curve compiles to an expression no human can review, and review is the point. |
| Interpolation available | no `smoothstep`; only linear segment joins | The curve vocabulary an agent may use is smaller than the one the IR offers. |
| `sendcmd` keyframe offsets | no discoverable pattern, **exit code 0, output file structurally valid** | A silently wrong timecode is the worst failure class there is. |
| A scale of 1.0 → 1.5 over a striped source | stripe spacing went 160 → 200 px (exactly 1.25×) | Scaling **magnifies the already-scaled picture**; a digital push-in that does not crop first resamples the resample. |
| image2 demuxer with a gap in the numbering (19 files present, 10 usable) | render stops at the gap, **10 frames instead of 19, exit code 0** | A truncated film is a valid file and a failed render at the same time. |

That last row is the one that decided the architecture rather than merely
informing it. If a numbering gap produces a short film and exit code 0, then
**exit code 0 is not evidence that the work was done.** A tool that cannot be
falsified cannot be regression-tested, and this project exists to make editorial
decisions testable.

## Decision

FFmpeg is used for what it is good at and nothing else: **demuxing, decoding,
colour conversion, resampling, and encoding.** Every pixel decision — crop,
scale, rotate, pan, blend, grade, dissolve — is made by a compositor we own, in
`crates/film-exec`, one frame at a time, on a pull-based
`render(Range<Frame>)`.

The IR's curves are evaluated by `film_exec::property::Property` and
`film_ir::Curve`. They are not compiled to anything. There is no intermediate
text format between the document and the pixels.

Two constraints fall out of this and are enforced structurally rather than by
convention:

- **C13 — previews and delivery are the same path.** A preview is the same
  `render(Range<Frame>)` call at a different `View` size. It is not a cheaper
  code path that could disagree with the expensive one, because there is no
  second code path to disagree with.
- **C15 — chroma subsampling never enters the compositor.** The decode boundary
  converts once to `yuv444p16le`; inside the compositor every pixel is full
  resolution. A 4:2:0 artifact can never become a picture decision.

## Consequences

**We took on the work.** The old path was a few hundred lines of string
assembly; the new one is a real rasteriser, and it took seven phases
(numeric kernel, colour and resampling, pull kernel, blending, geometry,
audio, captions). This was the correct trade, but it was not free.

**We now own correctness of resampling.** C14 makes the compositor responsible
for it. Bilinear with a resolved address, area averaging, and a real chroma
siting model are in `crates/film-exec/src/colour/resample.rs`, each pinned
against an analytic solution rather than against the old renderer — the old
renderer is not an oracle, it is a discarded implementation with known wrong
answers.

**We accepted a per-pixel cost.** The delivery path runs at about 5.7 ms per
frame on 20 workers (see [0002](0002-pull-based-constant-memory.md) for the
memory argument and the throughput record). The remaining hot spot is six
`powf` calls per pixel for the linear working-space transfer function, roughly
13 ms/frame of pure arithmetic. A LUT or `exp2` would remove it, and would
change the pixels in the low bits. **It is reported, not done:** C3 says the same
IR gives the same bytes, and a trade that buys speed by making the output depend
on a lookup table's rounding is a trade against the project's central claim.

**The path escaping and argument-size hazards moved rather than disappeared.**
Windows drive-letter colons still have to be escaped for the filter parser,
`ass` filter arguments still need `-filter_complex_script` past roughly 32 KB
(`CreateProcess` refuses longer command lines — we hit this at 92,818 characters),
and 158 JPEGs named `.png` still reach the decoder. What changed is that
film-lang checks these itself, before any subprocess starts.
