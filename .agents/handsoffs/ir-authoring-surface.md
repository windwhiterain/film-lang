# Handoff: the IR authoring surface (`feat/ir-surface`)

**Branch** `feat/ir-surface`, worktree `C:/resource/film-lang/.worktrees/ir`.
**Scope** `crates/film-ir/**`, `crates/film-exec/**`, the two crates' `Cargo.toml`.
Not mine: the root `Cargo.toml`, `.agents/SPEC.md`, `film-gate`, `film-cli`, `film-render`.

## What this branch is for

The execution side is finished and the IR cannot name half of it. `plan::Layer`
carries `opacity` and `blend`, `grade::Grade` carries six animated parameters,
`geom::Transform` carries a `Pivot` — and none of it is reachable from a film
document. This branch is the wiring, not a new capability: every field added here
lowers into machinery that already exists, is implemented, and is tested.

## Shape decisions (see the proposal for the reasoning)

| field | shape | neutral |
|---|---|---|
| `Track.order` | `usize`, `#[serde(default)]` | `0`; unique among video tracks or E034 |
| `Clip.opacity` | `f64`, `#[serde(default = 1.0)]` | `1.0`; outside `0..=1` is E035 |
| `Clip.blend` | `film_ir::BlendMode`, `#[serde(default)]` | `normal` |
| `Clip.grade` | `Option<film_ir::Grade>` — six `Knob`s, each `{value, curve}` | absent |
| `Clip.pivot` | `Option<film_ir::Pivot>` — normalised `{x, y}` of the window | absent = window centre |

`BlendMode` moved from `film-exec::blend` to `film-ir` (the wire vocabulary belongs
with the wire type) and `film-exec` re-exports it. The blend *maths* did not move:
`separable()` is now a trait method implemented in the same file with the same
bodies, because an inherent impl on a foreign type is not expressible.

## The one thing a reviewer should check first

`SCHEMA_VERSION` is `film-lang/3`. An old binary reading a `/3` document ignores
the unknown fields and renders a different film with exit code 0, so the bump is
load-bearing, not cosmetic. `crates/film-exec/tests/ir_surface.rs` pins the
pre-change render digests so the *neutral* case is provably unchanged.
