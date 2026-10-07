# 0004 — FFmpeg is a codec and a colour converter, and nothing else

- Status: accepted
- Date: 2025-10
- SPEC: §3, C14, C15, C3
- Related: [0001](0001-self-written-compositor.md)

## Context

[0001](0001-self-written-compositor.md) took geometry away from ffmpeg. This
record takes the rest: the compositor receives full-resolution planar pictures
and hands back full-resolution planar pictures. Everything between those two
points — YUV↔RGB, chroma siting, range, matrix — is ffmpeg's job, and it does
that job better and faster than we should reimplement.

The risk in that split is that a *conversion* silently becomes a *decision*. If
chroma subsampling, colour matrix, or siting is resolved anywhere inside the
compositor, then two different decoder paths could produce two different pictures
from the same document, and C3 fails.

## Decision

**The decode boundary converts once, to `yuv444p16le`, and the compositor only
ever sees that.** 4:2:0 is a storage format, not a working format. A pixel is
full resolution or the film is wrong; there is no middle state where the
compositor is deciding what a half-resolution chroma sample meant (C15).

**The resampling is ours, and we own its correctness** (C14). swscale handles
the YUV↔RGB conversion and the chroma siting at the boundary. The bilinear and
area resampling *within* the compositor — for scale, rotation, and the
footprint of a transformed layer — is `colour::resample`, and it is pinned
against analytic solutions rather than against ffmpeg's output.

**The working space is declared in the IR, never in an environment variable.**
C3 requires that the same document gives the same output; a colour space read
from the environment is not in the document, so the document does not determine
the output. `WorkingSpace` is `linear` (default) or `gamma_srgb`, carried in the
plan, and `View::delivery` converts on the way out.

## The siting is explicit, never `auto`

The single most dangerous form of this split is a conversion whose behaviour is
a function of ffmpeg's inference. `scale` accepts `in_h_chr_pos`,
`in_v_chr_pos`, `in_range`, `out_range` and `in_color_matrix`, and **we pass
every one of them explicitly.** The `auto` value is not a default we can rely on
across versions; it is a decision made by a component that is not part of this
project's contract, which is exactly what C3 forbids.

Verified available on the supported build (9.0.2, static): `yuv444p16le` is a
negotiable pixel format, and the `scale` filter exposes the five named controls.

## Consequences

**The two working spaces produce measurably different pictures, and that is
correct.** A black-to-white dissolve over 24 frames has a midpoint of **188** in
linear and **128** in gamma sRGB. The test
`the_midpoint_of_a_black_to_white_dissolve_is_188_or_128_by_working_space` pins
both, because "the transition looks smooth" is not a specification and a
midpoint is.

**Exposure is the one grading parameter that is not spatially uniform.** In gamma
sRGB, one stop of exposure is worth about 1.72 stops in the shadows and 2.22 in
the highlights; in linear it is one stop everywhere. This falls out of the
transfer function and is not a bug, but it means a grade authored against one
working space is a different grade in the other, which is why the space is
declared and reported rather than assumed.

**A plan round-trips through JSON with its colour assumptions visible.**
`--plan-only` marks the source colour as `declared: false` when the value is
inferred rather than stated, because `film_exec::plan::SourceColour::DEFAULT` is
an assumption this project makes on the agent's behalf and pretending otherwise
would be a lie in a machine-readable file. Carrying colour attributes in the IR
is tracked as a known gap: `MediaInfo` has no matrix/range/primaries/transfer
today, so the default is still a guess.

**Encoding is bit-exact where it can be, and bitexact flags are on by default**
(C3). The encoder writes `yuv444p16le` frames into a raw pipe and lets ffmpeg
encode them, so the bytes that reach the encoder are the bytes the compositor
produced — the same proof technique as the threading record in
[0002](0002-pull-based-constant-memory.md).
