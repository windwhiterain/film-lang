# Phase 5: `rubato` is unavailable, and the IR surface audio automation wants

> Status: written by the Phase 5 (audio) implementation. Nothing here is merged.
> `.agents/SPEC.md` is the only source of truth and is human-editable only, so this
> records two things that need a human decision rather than changing the SPEC.

## 1. SPEC §5.1 names `rubato`; it could not be used

SPEC §5.1 lists the audio module as `audio/ mix / loudness(EBU R128) / stretch(rubato)`.

**This worktree has no route to crates.io, and no version of `rubato` is in the
local registry cache**, so the dependency SPEC names is unavailable rather than
merely unfashionable. The stretch is implemented in-crate instead, as WSOLA
(`crates/film-exec/src/audio/stretch.rs`).

Measured, not assumed:

| claim | how it was established |
|---|---|
| pitch is preserved at 0.5x, 2x, 4x, 8x | autocorrelation period, 109 samples before and after every rate |
| output length is exactly `round(len / rate)` | asserted over 12 rates from 0.125x to 16x |
| drift against the picture at 4.0x is **0 samples (0.0000 ms)** | audio length vs `LayerTiming::len()` on the film's own integer clock |
| two runs are byte-identical (SPEC C3) | `audio_speed.rs::the_same_stretch_gives_the_same_bytes_twice` |

The old renderer's recorded figure was **~11 ms of drift at 4.0x** from chained
`atempo` stages, so this is the one number that is directly comparable.

**Why owning the algorithm is defensible here**, and this is the part worth a
human agreeing with:

* A rate library would not have been a tempo library. `rubato`'s `Resampler`
  changes *pitch*; a speed change needs time-domain stretching, which `rubato`
  reaches through `SincFixedIn`/`Async` framing with its own latency. SPEC would
  have been satisfied by a wrapper either way.
* The output length is *ours* to decide rather than a consequence of a
  resampler's internal buffering, and that is what makes the zero-drift figure
  structural instead of lucky.
* No SIMD path is chosen at runtime, so two machines pick the same correlation
  offset (SPEC C3).

**No staging is needed.** `atempo` is only defined over `[0.5, 2.0]` and *rejects*
anything outside it, which is why 4.0x needed two chained stages. WSOLA's
analysis hop is `round(synthesis_hop * rate)`, defined for every positive rate.
`numeric::atempo_stages` is untouched and still correct for the paths that speak
ffmpeg.

**Ask:** confirm WSOLA in `audio/stretch.rs` replaces the SPEC's `rubato`, or say
what should change. If the constraint is only the offline registry, `rubato` can
be swapped in later behind the same `Stretch` trait — but the zero-drift
measurement is a property of *this* implementation and would need re-measuring.

## 2. The IR surface gain automation wants

`Filter::Volume` today is `{ gain_db: f64 }` — a constant — and `Filter::AudioFade`
is `{ in_secs, out_secs }`. Neither can express a duck: a dip that follows a
narration and comes back when it stops, whose shape is a property of the edit
rather than of the clip's own length. `filtergraph.rs`'s `volume` and `afade` had
the same gap, which is why the old renderer could not do it either.

`GainCurve::from_decibels(Curve)` already accepts a curve whose keys are
decibels and interpolates in the decibel domain (the right domain for a duck: the
halfway gain of a 0 to -12 dB duck is `10^(-6/20) = 0.501`, not the linear
interpolation `0.626`). **Nothing in `audio/` needs to change when the IR lands** —
the wiring is a `match` arm over the enum.

**Ask:** add an animated sibling to `Filter::Volume`. Either

```jsonc
{ "op": "volume", "gain_db": -6.0 }              // existing: a constant
{ "op": "volume", "gain_db": { "keys": [...] } } // wanted: a curve in dB
```

or a separate `volume_curve` variant, which avoids a sum type inside a
`#[serde(tag = "op")]` enum. `audio/automation.rs` documents the seam.

**One smaller thing worth considering in the same pass:** SPEC §6's O(1)
amortised curve-evaluation table cannot hold for `b_spline`, because
`film_ir::Curve::evaluate` routes splines through a private Cox-de Boor basis that
`film-ir` does not publish. The audio gain path inherits exactly that limit. It is
already documented in `ledger.rs` and `property.rs`; fixing it needs `film-ir` to
publish the spline evaluation.

## 3. `Profile.target_lufs` is still dead

SPEC §8 lists this as a defect ("`Profile.target_lufs` 是死的") for Phase 8, which
owns gate wiring. Confirmed still true at `f8e5b10`: every profile declares a
`target_lufs` (`-23` for `broadcast` and `master`, `-14` for the social
platforms) and `gates::loudness_gate` compares against `film.audio.integrated_lufs`
instead, so `--profile broadcast` has never changed a loudness verdict.

**This phase deliberately did not wire it.** `loudness::normalise` takes a bare
`f64` target, and choosing between "the film" and "the profile" is a
delivery-policy decision that belongs in the gate, where a report can show it. The
finding is recorded on `normalise` so it is not rediscovered.

A side effect worth noting: because the gate is not the source of truth, the
kernel has to *agree* with `ebur128` or every film fails its own gate. That
agreement is pinned in `crates/film-exec/tests/audio_loudness.rs` against
`film_media::detect::measure_loudness` — the gate's own function, not a copy of
its parser — at **0.041 LU**, a tenth of the gate's 1.0 LU allowance.
