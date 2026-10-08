# The IR surface an agent needs to author a film

> Status: written by the `feat/ir-surface` branch. Nothing here is merged.
> `.agents/SPEC.md` is the only source of truth and is human-editable only, so
> this records the shapes as built, the rules as coded, and the alternatives that
> were rejected — for a human to accept or overturn, not for an agent to re-litigate.
>
> Provenance: the code, the fields and the tests of that branch are on the main
> line; this document was the one artefact not carried across with them, and is
> restored here from the original branch. Its claims are against the main line as
> of `2764813` — in particular the `film-cli` section at the end, which records
> how an integration risk that was real at the time got discharged.

`SCHEMA_VERSION` moves from `film-lang/2` to **`film-lang/3`**. A `/1` or `/2`
document is **refused** (E001) rather than quietly rendered, because every field
below changes what a document *means* and none of them changes what an old one
means by accident.

Five fields are added. Each is a capability `film-exec` already had and an agent
could not reach, with one exception — `Clip::pivot` — where the execution side
had a pivot and only a *fixed* one, and the point of the field is to name a
different one.

---

## 1. `Track.order: usize` — the compositing stack

| | |
|---|---|
| **Neutral** | `0`. Always serialised, unlike every other field here. |
| **Rule** | **E034** — two video tracks declaring the same `order` |
| **Reaches** | `Plan::compile_with` sets `Layer::z` from it |

`z` used to be the track's index in the file. Which track painted over which was
therefore a side effect of how the JSON happened to be written: convenient to
hand-write, and meaningless to generate, where a diff that reorders two tracks
changed the render.

**Why `0` and always written.** A track that does not state its place in the
stack has not said what it means, and the other four fields here all follow the
"skip the default, keep the document short" rule that `Clip.speed` already
follows. `order` is the exception because it is the one field whose *absence* is
the ambiguity. A document naming no `order` at all therefore serialises to two
tracks both at `0` and is refused, which is the rule working and not a trap: the
field is in the schema, its default is published, and `support::track_ordered`
makes every test that stacks tracks say which one is on top.

**Why duplicates are refused rather than tie-broken.** Two tracks both claiming
`order: 0` is a document that does not say which is in front. Falling back to
document order is the exact rule this field exists to replace, and doing it
silently would make `order` a suggestion. E034 issues one error per offending
track, each carrying the field path `tracks[i].order`, and **deliberately no
suggestion**: any other number would be a guess about which of the two the
author meant on top.

**Why only video tracks.** Audio beds are summed and caption cues are drawn in
track order, so neither has a z-order that could be ambiguous. Two audio tracks
at the same `order` is not a contradiction and refusing it would be a rule about
a number nothing reads.

**Rejected:** *keep document order and just document it* — the cost is that a
generated document's diff is not a statement about the picture, which is the whole
reason the field was asked for. *Make `order` optional* — an absent `order` is
exactly the ambiguity above. *Refuse a non-contiguous set* (`0, 5, 9`) — legal
and occasionally what a caller has, and refusing it buys readability rather than
correctness.

The plan refuses too, as `ExecError::SharedTrackOrder`, reading E034 out of
`film_ir::validate` rather than re-deriving it — so `film-lang validate` and
`Plan::compile` cannot describe the same fault differently. Both checks share one
validate pass, because asking once per rule would make the plan's cost a function
of how many rules the plan enforces.

---

## 2. `Clip.opacity: f64` — the layer's own weight

| | |
|---|---|
| **Neutral** | `1.0`, skipped when it is `1.0` |
| **Rule** | **E035** — outside `0..=1`. Suggests `1.0` for above, `0.0` for below |

Two independent weights, on purpose: the layer's own opacity and the weight a
transition puts on it. A clip can be held at half opacity *through* a dissolve
that is simultaneously at half weight, and collapsing them into one number makes
that clip inexpressible.

**Why a range rule at all.** `Layer::opacity` is an `f32` in the compositor and
an `f64` on the wire, and the narrowing is exact for every `f64` in `0..=1` at the
values anyone writes. Outside the range it is not a matter of precision: an alpha
above one is not "mostly opaque", it is a document that has not said what it
means, and below zero is not a negative opacity but an arithmetic accident. E035
carries a suggestion clamped to the nearer end, because unlike E034 there *is* an
obvious intended value here — a bounded number with two ends.

**Rejected:** *no rule, clamp at the compositor* — a clamp is silent, and
SPEC C8's silent-failure class is exactly a document that renders something other
than what it says. *`Option<f64>`* — the neutral value is a real, common value
rather than a special case, so there is nothing for the `Option` to distinguish.

---

## 3. `Clip.blend: BlendMode` — the mode, moved into the IR

| | |
|---|---|
| **Neutral** | `Normal`, skipped when it is `Normal` |
| **Rule** | none needed — a closed 15-value enum |
| **Reaches** | `Layer::blend`, via a `Separable` trait implemented in `film-exec` |

`BlendMode` **moved from `film-exec` to `film-ir`.** The fifteen formulas stayed
in `film-exec`, behind a `Separable` trait.

**The split.** A blend mode is a *word an agent types*, so it belongs with the
rest of the document vocabulary beside `Transition` and `Filter` — an agent that
can name a transition but not a blend is a gap in the surface, not in the
compositor. What a mode *does* is execution, and `film-ir` must not depend on
ffmpeg. An inherent `impl` on a foreign type is not expressible in Rust, so the
behaviour is attached through a trait the vocabulary does not know about; the cost
is one added import in `film-exec/tests/transitions.rs` and no change to any of
its fifteen-mode data or assertions.

**Exhaustiveness is now enforced twice, which is the point.** A sixteenth mode is
an edit to `BlendMode::ALL` *and* a match arm in `Separable`, both build errors.
`transitions.rs::all_modes()` now returns `BlendMode::ALL` rather than a second
hand-written list, so the 15-mode table cannot silently stop covering the effect
set. The schema's blend list and the `name()` mapping are both derived from the
same constant.

**Why `Normal` is skipped but the pivot's centre is not.** `normal` is the value
every clip that is not compositing already implies, and writing it on all of them
is noise. A pivot of exactly `(0.5, 0.5)` is the same *picture* but a different
*statement* — see §5.

**Rejected:** *keep the enum in `film-exec` and have the IR store a string* — a
string is not a closed set, so "unimplemented means error" stops being true in
the type and the schema cannot publish the list. *Declare only the four modes
ffmpeg's `blend` filter has* — the filter has more than that, and a document
limited to what one backend happens to implement is limited by the backend.

---

## 4. `Clip.grade: Option<Grade>` — six knobs, each constant or curved

| | |
|---|---|
| **Neutral** | absent block == every knob at its neutral value |
| **Rules** | **E036** knob set as both value and curve · **E037** knob also set via `ColorAdjust` · **E038** constant temperature off the daylight locus |
| **Reaches** | `Grade::from_clip`, all six properties |

```json
"grade": {
  "exposure":    { "value": 0.5 },
  "temperature": { "curve": { "timebase": "timeline", "interp": "linear",
                              "keys": [ {"at": 0, "value": 6500},
                                        {"at": 47, "value": 4200} ] } },
  "contrast":    { "value": 1.1 }
}
```

Six parameters, each `{ value, curve }`:

| knob | neutral | why that number |
|---|---|---|
| `brightness` | `0.0` | an offset; zero changes nothing |
| `exposure` | `0.0` | a count of stops; zero stops is no exposure change |
| `contrast` | `1.0` | a slope about mid-grey; one is the identity |
| `saturation` | `1.0` | a slope about luma; one is the identity |
| `gamma` | `1.0` | a power; one is the identity |
| `temperature` | `6500.0` | D65, the white BT.709 is defined against |

**Why a block of six `Knob`s rather than twelve flat fields.** It follows the
`Clip::speed` / `speed_curve` precedent — a scalar plus an optional curve, both
set is a contradiction — but grouped, so E036 is written **once** and a seventh
knob cannot forget to be validated. With twelve flat fields the rule is written
twelve times, and the twelfth is the one that gets forgotten.

The six neutral values are an **exhaustive `match`** in `Grade::neutral`, so a
knob added without one is a build error rather than a grade that silently
defaults to 0 in one crate and 1 in the other. `declared_neutrals()` derives the
published table from `knobs()` and `neutral()`, so the schema cannot name a knob
the type lacks or miss one it has.

**E037 — refused, not merged.** A knob named both in `grade` and in
`ColorAdjust` is two answers to one question. `grade` is the superset; the older
filter spelling keeps working on its own. `Grade::from_clip` reads the block first
and the filter second, so the filter wins where both somehow arrive — the other
order would make the block unreachable for those four knobs.

**E038 — a refusal that is deliberately asymmetric.** A **constant** temperature
outside `4000..=7000` K is refused, because a constant is a *choice*, and `550`
where `5500` was meant is a typo that the locus's clamp would hide. A **curve** is
allowed to leave the locus, because a curve is a *trajectory* whose value follows
from key placement, and `daylight_locus` already clamps every evaluation. The
asymmetry is the point and is tested as one: refusing both would forbid a fade
from 6500 K to a value the final key does not quite reach, and refusing neither
would let the typo through. E038's suggestion is the clamped value, which here
*is* knowable — a scalar has exactly one intended candidate.

**Why the block is not skipped when all six are neutral.** `Knob::is_empty`
skips a knob that says **nothing**; `0.0` is not nothing. An agent that writes
out a whole grade gets six lines in its output and an unchanged render, which is
visible and harmless. A per-knob comparison against the neutral table would need
its own list kept in step with the six numbers — a second place to forget.

**Rejected:** *an untagged `f64 | Curve`* — it makes "both" unspellable rather
than diagnosed: an agent gets serde's "did not match any variant" with no code, no
field and no suggestion. *exposure/temperature as flat scalars only* — the brief
asks for all six animatable, and the two scene-referred knobs are the ones an
agent animates most. *Reuse `ColorAdjust` and extend it to six* — then the knobs
are filters, they compete for position in the filter list, and E032's refusal of
a clip carrying both an animated `motion` and the static three would extend to
grading for no reason.

---

## 5. `Clip.pivot: Option<Pivot>` — which part of the picture moves

```json
"pivot": { "x": 0.5, "y": 0.25 }
```

| | |
|---|---|
| **Neutral** | absent == the centre of the clip's window, i.e. `(0.5, 0.5)` |
| **Rule** | **E039** — a pivot with no scale and no rotation |

**Why it is a fraction of the window, not a point.** A pivot says *which part of
the picture* the move is about, and the same film at a quarter size must move
about the same part — SPEC C13's contact sheet is the same film frame. A pivot in
pixels would be a quarter of itself there. `(0.5, 0.5)` is exactly the centre of
whatever is visible, so naming it equals naming nothing, the same property
`Clip::speed` has.

It is resolved in `TransformTrack::at()` and nowhere else, as
`x + p.x * w`. The window is a per-frame value, so resolving the pivot at plan
time would pin a crop animation's pivot to its first frame.

**Why `(0.5, 0.5)` is kept rather than folded into `None`.** The picture is the
same and the *statement* is not. A plan that reports what the document said is
worth more than a byte saved, and folding it would make the serialised form of two
different documents identical.

**Why it is not curve-bearing.** It is a static point, so it is not in
`Motion::curves()` and cannot be animated. `the_pivot_is_not_an_animated_property`
states this so a reader does not take its absence from the motion surface for an
oversight. A pivot that moves is a pan, which already exists.

**Why E039 says "no scale and no rotation" and not "no transform".** A pan is an
offset applied *afterwards* and a crop decides which pixels exist; neither reads
the pivot. Only a scale and a rotation consume it, so a pivot on a clip with
neither is a field nothing will ever look at.

**No range rule, deliberately.** Values outside `0..=1` are legal: a centre of
interest off-frame is a real choice — a rack focus into the next shot, a subject
entering from the left. Refusing them would be refusing a legitimate intent to
clamp a number that is already meaningful where it is.

**Rejected:** *pixels* — breaks SPEC C13, above. *per-axis rotation order* — a
rotation centre and a scale centre being different is a real NLE concept, but it
is a second pivot and one field is the honest minimum. *a curve-bearing pivot* —
see above; it duplicates pan.

---

## What was deliberately not changed

**`geom.rs` placement semantics.** `Drawn::covered` (the mask) and `Drawn::bbox`
disagree for a box smaller than the canvas: `bbox` centres the *scaled content*
on the canvas, while `Placement::preimage` scales about the *pivot* and treats the
pivot's source coordinate as its canvas coordinate. They differ by
`(1 - s) * pivot`, which is zero when the scale is one and the picture is the
canvas's size — so almost every geometry fixture in the tree cannot see it.

Measured for a 4x2 picture on an 8x4 canvas at scale 1.0: `bbox` is
`{x: 2, y: 1, w: 4, h: 2}`, the mask is rows 0..1 columns 1..3, and the picture
is painted in the corner. The one-pixel halo on `region` is not the cause; it is
deliberate and a generous rectangle only costs a rejected pixel.

Choosing between the two models is not a typo fix. `numeric::Finish`'s doc says a
frame smaller than the canvas is centred, which is the `bbox` model, but
`tests/geometry.rs` pins the other one in the same test bodies, and the push-in
recipe is affected too. A fix was prototyped and reverted: it moved five
deliberately-derived existing tests and the prototype's own arithmetic could not
be reconciled with the code's actual output. It is recorded at the point of the
disagreement in `geom.rs` rather than settled by the agent that found it, and
`tests/geom_coverage.rs` pins only what is undisputed.

**Three `incompatible_msrv` warnings in `encode.rs`.** The `as_chunks_mut` calls
are stable since 1.88 against a declared MSRV of 1.85. On this toolchain
`#[allow(clippy::incompatible_msrv)]` makes the pass fail with a spurious
`unstable library feature str_as_str` error, so silencing it that way is worse
than three warnings. **This needs an MSRV policy decision**, not a lint fix.

**`film-cli` and `film-render`, and how they got fixed.** At the time these five
fields landed, `film-cli` and `film-render` held exhaustive `Track {}` / `Clip {}`
struct literals and could not compile against the new IR, and this branch did not
own them. `film-render` has since been deleted and `film-cli`'s construction sites
swept, so `cargo build --workspace --all-targets` is clean. **Worth knowing how**,
because it is the one integration risk in this change and it was discharged by
other people:

* A film document that a *machine* writes can now round-trip through a reader
  without losing anything, because every new field has a default the reader
  supplies. A *Rust struct literal* has no such thing — it is exhaustive by
  construction, so adding a field is a compile error at every site that spells one
  out. That is the mechanism working, not an oversight, and it is why the error
  count on the day was proportional to the number of literals rather than to the
  size of the change.
* The rule for whoever adds the *next* IR field is therefore: the field's neutral
  value has to be reachable without the caller naming it, or the fix lands in
  every construction site rather than in one. Every field here defaults from
  `serde`, and `Track::order` is the one that defaults to a value the validator
  will then refuse on a multi-track document — deliberately, and called out under
  §1.
