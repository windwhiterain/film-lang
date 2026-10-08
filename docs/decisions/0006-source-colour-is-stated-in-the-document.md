# 0006 — A source's colour is stated in the document, or it is named as a guess

- Status: accepted
- Date: 2025-10
- SPEC: §8.6, C15, C3
- Related: [0001](0001-self-written-compositor.md), [0004](0004-ffmpeg-as-codec.md)

## Context

[0004](0004-ffmpeg-as-codec.md) put the YUV↔RGB conversion at the decode
boundary and required it to state which matrix, range and siting it assumed.
That statement lived in `film_exec::plan::SourceColour` and reached the
compositor as a **parameter of `Plan::compile_with`**.

One parameter is one belief for a whole film. An SD insert cut against an HD
master is ordinary editing, and it could not be expressed at all — not encoded
badly, not defaulted: the API had nowhere to put the second answer. The
`--plan-only` output admitted this in a single hand-written `note`, and no test
could hold the admission still, because the note was prose in a reporting
function rather than a consequence of compiling.

Two things follow from where the type lived. The document could not say what a
source was, and the compositor had to believe something about every source it
was handed.

## Decision

**`SourceColour` moves into `film-ir` and `MediaInfo::colour` carries it.**
`Plan::compile` reads each asset's own declaration. `compile_with` keeps an
optional override for a preview or a test that wants to name a colour without
building a document.

Three decisions inside that:

**The field is `Option<SourceColour>`, not a `SourceColour` with a serde
default.** An asset that says nothing writes no `colour` key at all. A default
would serialise an undeclared source as `bt709`, and the next reader — a probe,
a validator, a second agent — could no longer tell a declaration from a default.
That confusion is the entire thing the field exists to remove, so it must not be
reachable through a missing key.

**The probe resolves all three attributes or none.** A stream that declares
`color_space` but not `color_range` is not half-known; it is a container that
someone filled in one field of. Completing it from defaults is the compositor
deciding on the author's behalf, so `colour_of` returns `None` and the asset
stays undeclared.

**Only matrix, range and siting are carried.** Not `primaries`, not `transfer`.
Those are properties of an *appearance* transform this compositor does not
perform; carrying them would imply it honours them.

### The fallback, and why it stays

A decode has to believe something. An undeclared source is read as
`SourceColour::DEFAULT` — BT.709, limited range, centred chroma — rather than
refused, because refusing would make every document written before the field
unrenderable.

What changed is that the belief is **named**. `Layer::colour_is_declared`
separates the two, and every undeclared asset is listed once in `Plan::notes` by
id, with what it is being read as. The loop is over assets, not clips: a belief
printed once per clip is noise, and noise is what made the old single note
unauditable.

## Consequences

**BT.240 became real.** The IR can now say `smpte240`, and mapping it to BT.709
would decode a genuine BT.240 source with the wrong matrix while the plan
reported the matrix the document asked for. `YuvMatrix::Bt240` therefore has its
own coefficients, derived from Kr 0.240 / Kb 0.110 by the same arithmetic as the
other two.

**ffmpeg gets one substitution, and the report does not.** `in_color_matrix`
rejects the bare name `smpte240m`, so BT.240 is requested as `fcc`.
`describe_colour` prints the *declared* name, so the substitution cannot hide
behind the argument it was written into.

**`encode.rs` lost a duplicate.** It carried its own copies of the matrix and
range conversions; both now call the ones in `plan.rs`, so adding a matrix
cannot leave one site behind.

**`SCHEMA_VERSION` is `film-lang/4`.** A new optional field with
`skip_serializing_if`, so old documents still parse and new ones carry the key
only when it was stated.

## What pins each claim

Each of the three decisions above is held by a mutation, not only by a test that
agrees with the code:

| Mutation | Caught by |
|---|---|
| `colour_of` completes a partial stream from defaults | `a_partially_described_stream_declares_nothing`, `a_null_attribute_is_not_a_value` |
| the colour is taken from the film's first asset for every layer | `each_layer_is_read_as_the_colour_its_own_asset_declared` |
| the per-asset note loop is skipped | `an_asset_that_declares_nothing_is_named_in_the_notes`, `one_undeclared_asset_is_noted_once_however_many_clips_use_it` |
| `media.colour` becomes a defaulted value rather than `Option` | does not compile — the field is load-bearing across the tree |

The last row is the interesting one: `Option` is not a convenience here, it is
what makes "declared" and "defaulted" two states rather than one.