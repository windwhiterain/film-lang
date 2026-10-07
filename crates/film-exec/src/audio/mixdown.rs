//! The mixdown: a [`Plan`]'s beds, resolved into one window of samples.
//!
//! # The window is the mixdown
//!
//! **A range render does not start at timeline frame zero, and its audio must
//! not pretend it does.** That is the bug this module exists to not have. The
//! old quality gates reported every finding at a plausible-looking and entirely
//! wrong timecode, because a range render counted from zero and every consumer
//! downstream inherited the count. [`crate::ledger::FrameLedger`] already carries
//! the window's `frame_origin`; this module is where that origin reaches the
//! audio.
//!
//! Concretely: a bed at timeline frame 100, in a render of `[50, 150)`, is
//! placed at **sample `samples_for_frames(50)`** — the window's frame 0 — and not
//! at `samples_for_frames(100)`, which would put it 50 frames late. The old
//! spelling of that mistake is not hypothetical: it is the +37.9 dB ramp's cousin,
//! the class where the numbers are all real and attached to the wrong instant.
//!
//! It is a **window**, not a film, for two reasons. A preview of `[a, b)` should
//! cost the audio of `[a, b)`, not of the whole film; and a windowed mix is the
//! only way the origin can be wrong loudly — mix the whole timeline and slice,
//! and the slice is right by construction, so the offset never has to be reasoned
//! about at all and a regression in it is invisible.
//!
//! # What happens to each bed, in order
//!
//! ```text
//! overlap the window -> decode only the source it needs -> stretch -> gain -> sum
//! ```
//!
//! Every step before the sum, for the reason [`crate::audio`] gives at length: a
//! time-domain stretch and a gain envelope are decisions about where a waveform's
//! energy sits, and they are made against the source rather than against an
//! already-summed bed.
//!
//! # Silence holds its length
//!
//! A bed that overlaps the window contributes [`crate::audio::Samples::silence`]
//! of exactly the window's remaining length rather than nothing, so the mix is
//! always `samples_for_frames(window length)` samples. A mix shorter than its
//! window is a film whose audio drifts away from its own picture by exactly the
//! difference, and no gate reports it.

use std::ops::Range;
use std::path::Path;

use film_ir::{Fps, Frame};

use crate::ExecError;
use crate::audio::{
    AudioFormat, GainCurve, MixReport, Samples, loudness, mix, samples_for_frames, stretch,
};
use crate::plan::{AudioBed, Plan};

/// One window's worth of mixed audio.
#[derive(Debug, Clone, PartialEq)]
pub struct Mixdown {
    /// Exactly `samples_for_frames(window length)` samples per channel. The
    /// equality is asserted in `tests/audio_wiring.rs` rather than trusted.
    pub samples: Samples,
    pub report: MixReport,
    /// The timeline frame this mixdown starts at. **Published, not inferred**:
    /// a consumer holding this audio has to be able to ask which frame of the
    /// film it is hearing, and counting is how the old gates got it wrong.
    pub origin: Frame,
    /// The loudness after any normalisation, for a report and for the gate that
    /// re-measures the encoded file.
    pub loudness: Option<f64>,
}

/// Mix every bed of `plan` that overlaps `window`.
///
/// `target_lufs` is applied to the **sum**, not to each bed, and only when the
/// mix is not digital silence. Normalising beds individually and then summing
/// is a different number from normalising the sum, and it is the same class of
/// error as averaging the mix — see [`crate::audio::mix`].
pub fn mixdown(
    plan: &Plan,
    window: Range<Frame>,
    format: AudioFormat,
    root: &Path,
    target_lufs: Option<f64>,
) -> Result<Mixdown, ExecError> {
    let fps = plan.film_fps;
    let origin = Frame(window.start.0.max(0));
    let end = Frame(window.end.0.min(plan.total.0)).max(origin);
    let count = (end.0 - origin.0).max(0);

    let mut beds = Vec::new();
    for bed in &plan.beds {
        let Some(span) = overlap(bed, origin, end) else {
            continue;
        };
        beds.push(resolve_bed(bed, span, origin, fps, format, root)?);
    }

    let (mut samples, report) = mix(&beds, Frame(count), fps, format)?;

    if let Some(target) = target_lufs {
        // `normalise` declines on digital silence and reports it, rather than
        // computing `10*log10(0/0)` and handing the encoder a NaN.
        loudness::normalise(&mut samples, target)?;
    }
    // Measured **after** any normalisation, so the number published here is the
    // level the encoder is about to be handed rather than the level the beds
    // happened to sum to.
    let loudness = loudness::integrated_lufs(&samples);

    Ok(Mixdown {
        samples,
        report,
        origin,
        loudness,
    })
}

/// The part of a bed that the window actually reaches, as clip-local frames.
///
/// `None` when the bed misses the window entirely, which is the common case for
/// a preview and the reason a range render does not decode the whole film.
fn overlap(bed: &AudioBed, origin: Frame, end: Frame) -> Option<Range<Frame>> {
    let start = bed.at.0.max(origin.0);
    let stop = bed.end().0.min(end.0);
    if stop <= start {
        return None;
    }
    // Clip-local, because both the gain curve and the source lookup are on the
    // clip's own clock. `frames_for_samples`-style rounding does not belong
    // here: these are frames on both sides.
    Some(Frame(start - bed.at.0)..Frame(stop - bed.at.0))
}

/// Decode, stretch and gain one bed's overlapping part, ready to be summed.
///
/// The decode is **narrowed to the overlap** before it happens. Asking ffmpeg
/// for a clip's whole source range and discarding most of it would make a
/// preview of one second decode a four-minute take, which is the cost model the
/// pull-based design exists to remove.
fn resolve_bed(
    bed: &AudioBed,
    span: Range<Frame>,
    origin: Frame,
    fps: Fps,
    format: AudioFormat,
    root: &Path,
) -> Result<crate::audio::mix::Bed, ExecError> {
    let timing = bed.timing(fps)?;
    let first = timing
        .source_frame_at(span.start)
        .map_err(|e| e.in_clip(&bed.clip_id))?;
    let last = timing
        .source_frame_at(Frame(span.end.0 - 1))
        .map_err(|e| e.in_clip(&bed.clip_id))?;
    let from = first.0.max(0) as f64 * bed.asset_fps.den as f64 / bed.asset_fps.num as f64;
    let to = (last.0 + 1).max(0) as f64 * bed.asset_fps.den as f64 / bed.asset_fps.num as f64;

    let path = root.join(&bed.asset_path);
    let mut samples = crate::audio::codec::decode_range(&path, from, Some(to), format)
        .map_err(|e| e.in_clip(&bed.clip_id))?;

    // Stretch against the source, before anything is summed. The output length
    // is `round(len / rate)` samples and is derived from the input, never
    // accumulated, which is why a stretched bed has zero measured drift against
    // the frame grid where the old chained `atempo` drifted 11 ms.
    let rate = bed_rate(bed)?;
    if (rate - 1.0).abs() > f64::EPSILON {
        samples = stretch(&samples, rate).map_err(|e| e.in_clip(&bed.clip_id))?;
    }

    // The gain, on the clip's own clock: `local_of` is what makes a curve
    // authored over a clip's frames read over the clip's frames rather than
    // over the programme's.
    let mut gain = GainCurve::from_decibels(bed.gain_db.clone());
    let to_place = samples_for_frames(span.end.0 - span.start.0, fps, format.sample_rate);
    let wanted = to_place.max(0) as usize;
    if samples.frames() < wanted {
        // The mix places sample-for-sample, so a bed that is short leaves a gap
        // for its last fraction of a frame -- not an error, just silence where
        // the picture is moving. Topping it up keeps the timeline honest.
        let mut padded = Samples::silence(wanted, format);
        for n in 0..samples.frames() {
            for c in 0..format.channels {
                padded.add_at(n, c, samples.sample(n, c));
            }
        }
        samples = padded;
    } else if samples.frames() > wanted {
        let mut trimmed = Samples::silence(wanted, format);
        for n in 0..wanted {
            for c in 0..format.channels {
                trimmed.add_at(n, c, samples.sample(n, c));
            }
        }
        samples = trimmed;
    }
    gain.apply(&mut samples, Frame(span.start.0), fps)?;

    Ok(crate::audio::mix::Bed {
        clip_id: bed.clip_id.clone(),
        // **The origin, applied here.** A bed's timeline position minus the
        // window's origin is where it belongs in *this* mixdown. Everything
        // above this line worked in absolute timeline frames; this is the one
        // place the translation happens, and it is a subtraction rather than a
        // count, so a bed past the window cannot be misplaced by its own length.
        at: Frame(bed.at.0 + span.start.0 - origin.0),
        samples,
        gain: GainCurve::unity(),
    })
}

/// The one rate this bed is stretched by.
///
/// **A speed curve is refused, not approximated.** `stretch` takes a single
/// multiplier, and a curve is a rate that moves per frame. Substituting `1.0`
/// would place a speed-ramped clip's *original* audio under a time-compressed
/// picture: the whole bed is the wrong length, the film drifts from there on,
/// and nothing reports it — the exact failure class SPEC §8 is a list of.
///
/// `SpeedSpec::from_clip` folds a curve whose keys all carry the same value into
/// a `Constant` first, so only a genuinely varying one reaches this refusal and
/// the refusal is narrow.
fn bed_rate(bed: &AudioBed) -> Result<f64, ExecError> {
    match &bed.speed {
        crate::plan::SpeedSpec::Constant { num } => {
            Ok(*num as f64 / crate::ledger::SPEED_DEN as f64)
        }
        crate::plan::SpeedSpec::Curve(_) => Err(ExecError::Unimplemented {
            what: "audio for a clip whose speed varies over time",
            phase: "the mixer stretches at one rate; a speed curve needs one rate per frame",
            detail: format!(
                "clip `{}`: its picture is retimed exactly, but `stretch` takes a single \
                 multiplier and there is no per-frame rate yet. Rendering the bed \
                 unstretched would play the original audio under a time-compressed \
                 picture and drift for the rest of the film",
                bed.clip_id
            ),
        }),
    }
}
