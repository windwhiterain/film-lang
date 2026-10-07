# 0003 — Audio is mixed in the f64 sample domain, not in a filtergraph

- Status: accepted
- Date: 2025-10
- SPEC: §3, C16
- Related: `.agents/proposals/audio-phase-5-rubato-deviation.md`

## Context

The same argument as [0001](0001-self-written-compositor.md), applied to sound.
There was one extra problem, which is that the failure was **audible and
invisible at the same time**: the old path produced a file that played, at a
plausible volume, with a loudness ramp nobody asked for.

The measured instance: 19 audio beds over a 258-second film, mixed with
`amix`. `amix` normalises by the number of inputs by default, so the sum was
divided by 19 — a ramp of **+37.9 dB** across the film, rising as beds came and
went. `normalize=0` fixes it. The fix is one flag, and the reason it was wrong
for six months is that nothing about the output file says "too quiet in the
first ten seconds".

## Decision

C16: audio is decoded to **f64 samples**, mixed in the sample domain, measured,
and encoded — all in `crates/film-exec/src/audio/`. ffmpeg demuxes and decodes;
it does not mix, does not fade, does not change speed.

The mixing rule is **sum, not mean.** Beds are summed with their own gains
applied per bed. There is no division by the number of active beds, so a bed
entering the mix does not make the rest of it quieter.

## The measurements

| Quantity | film-exec | old filtergraph path |
|---|---|---|
| A/V drift after a speed change | **0 samples (0.0000 ms)** at 4× and 8× | ~11 ms |
| Loudness, ours vs `ebur128` on the delivered file | **0.041 LU** | — |
| K-weighting vs BS.1770-4 published coefficients | 1e-6 | — |
| `atempo` staging needed for a given rate | none (self-written WSOLA) | 1–2 stages |
| Drift at a rate that divides a frame evenly | 0 at every tested rate | — |

**EBU Tech 3341 test 1 passes** (a full-scale 997 Hz sine reads −3.01 LUFS; a
−23 dBFS sine reads −23 LUFS; a stereo sine of the same amplitude reads 3 dB
higher; digital silence measures as silence and not as NaN).

Drift is the number that decided the phase. The old path drifted by about 11 ms
across a speed change — small enough to pass a casual listen, large enough that
a four-minute film visibly desynchronises, and **completely invisible to a
quality gate** because a gate measuring the delivered file sees matching stream
durations. Our figure is 0 because speed is applied by consuming exact frame
counts, not by resampling a time base.

## Three bugs the differential test found

Recorded because each is a shape of mistake worth recognising, not because they
are interesting individually:

1. **The gain curve was indexed by sample number.** `apply` looked up a curve
   with the sample's own index, so a duck intended to fall over 48 frames landed
   2000× too fast. A sample belongs to the frame it starts in, and the curve is
   read at that frame — `every_sample_gets_exactly_the_curves_value_at_its_own_frame`
   and `the_gain_holds_across_the_samples_inside_one_frame` now pin both halves.
2. **The WSOLA correlation search needed the previous frame's position.** Searched
   from scratch each time it produced a 440 Hz tone that came out at 453 Hz —
   **46 cents** sharp. Correlating against the position the previous frame found
   is what makes the search a search rather than a resample.
3. **`decode_range` passed the endpoint to `-t`.** An inclusive end is one frame
   too long at every boundary.

## Consequences

**We rejected a dependency, and the SPEC's reason for it was wrong.**
`rubato` was named in the SPEC as the time-stretch library to use. It is not:
crates.io's `rubato` is a *resampling* library (arbitrary ratio between two rates),
not a *time-stretch* library (rate change with pitch preserved). The SPEC's
wording was the error, not the dependency's absence. A self-written WSOLA
satisfies the actual requirement — pitch preserved, output length exactly
`round(length / rate)` — and adds no key. The deviation and its measurement are
in `.agents/proposals/audio-phase-5-rubato-deviation.md`.

**Loudness measurement is ours, and it is cross-checked, not trusted.** A gate
that used our own meter to check our own mixer would be circular, so
`crates/film-exec/tests/audio_roundtrip.rs` renders a real file and measures it
through `film_media::detect::measure_loudness` — the same door a user comes
through — and requires agreement within 0.1 LU. The 0.041 LU figure is that
comparison, not a self-consistency check.

**A speed-curved audio bed is refused rather than played unchanged.** We can
express an animated *picture* speed exactly; an animated *audio* rate would need
the stretch to be defined per output frame rather than once per bed, and getting
it wrong produces audio that is subtly out of sync and sounds fine.
`a_speed_curved_bed_is_refused_rather_than_played_unchanged` makes that an error
with a name, because silently playing it unchanged is the failure mode this
project exists to prevent.
