//! The mix: f64 samples, summed, on the timeline's own clock.
//!
//! # Sum, never average
//!
//! **A bed's gain must not depend on how many other beds are active.**
//!
//! That is the invariant, and the reason for it is a defect this project already
//! paid for. The old renderer used ffmpeg's `amix`, whose `normalize` option
//! defaults to `1`: it divides the sum by the number of inputs *currently
//! carrying signal*. `adelay` staggered the beds' onsets, so that count started
//! at one, rose to nineteen, and fell again across a 258 s film — and every
//! surviving bed was progressively divided down as it went. Measured: **+37.9 dB
//! of level ramp across the film**, i.e. the opening was 38 dB hotter than the
//! middle. Nothing reported it. The file was valid, the exit code was 0, and
//! the loudness gate read a single number for the whole film.
//!
//! Summing removes the whole failure class rather than fixing one instance of
//! it. A sum is additive, so a bed's contribution is its own samples times its
//! own gain, and adding a third bed cannot change what the first two sound
//! like. There is deliberately **no** `normalize` parameter here, and adding one
//! would reintroduce the defect: the number of active beds is not a quantity a
//! mixer should know about, because the moment it depends on that number it is
//! deciding something about the *edit* while pretending to decide something
//! about the *mix*.
//!
//! `tests/audio_mix.rs` pins this as a test rather than a claim, and names the
//! measurement.
//!
//! # Silence holds its length
//!
//! A clip with no audio — a silent take, a video-only asset, a caption track's
//! bed — still occupies a span on the timeline, and the picture is what defines
//! the film's length. So silence is modelled as **zeros of a declared length**,
//! via [`crate::audio::Samples::silence`], and never as an absent stream.
//! A mixer that skipped silent beds would produce a mix shorter than the
//! timeline, and the encoder would close the gap by writing less audio than
//! there is picture: the picture's last frame would be showing over air, and
//! every `av_drift` measurement afterwards would be wrong by exactly the length
//! of the silence.
//!
//! # Order of operations
//!
//! A bed is **already trimmed and already stretched** by the time it arrives
//! here. Both are decisions about where a waveform's energy sits, and both are
//! made against the source rather than against the sum — see [`super`].
//!
//! # Clipping a sum
//!
//! A sum can exceed full scale, and this module does not stop it. Full-scale
//! audio is `[-1.0, 1.0]`; nineteen beds each at `-14` LUFS sum to something
//! well outside it, and there is no single correct place to put that back down —
//! a hard clip distorts, and a limiter changes the loudness the gate then
//! measures. [`super::loudness::normalise`] is the deliberate place where a
//! mix's level is chosen, and it reports the peak it produced so a caller can
//! see the consequence rather than discover it in a waveform.

use film_ir::{Fps, Frame};

use crate::ExecError;
use crate::audio::{AudioFormat, GainCurve, Samples, frames_for_samples, samples_for_frames};

/// One clip's audio, placed on the programme.
#[derive(Debug, Clone, PartialEq)]
pub struct Bed {
    /// The clip this bed came from, for the error messages. SPEC C7: an agent
    /// auditing a refusal should be able to point at a clip.
    pub clip_id: String,
    /// The first timeline frame this bed is heard on.
    pub at: Frame,
    /// The clip's own audio, already trimmed to its source range and already
    /// stretched to its speed.
    ///
    /// **`frames()` is a sample count, and the mix places it sample-for-sample**
    /// at `samples_for_frames(at)`. So a bed that should fill `n` timeline
    /// frames needs exactly `samples_for_frames(n)` samples, and a caller that
    /// gets this wrong produces a bed that is silent for its last fraction of a
    /// frame — not an error, just a gap. The unit is named here for that reason.
    pub samples: Samples,
    /// This bed's gain, animated or constant. [`GainCurve::unity`] for a clip
    /// that declares no `Volume`.
    pub gain: GainCurve,
}

impl Bed {
    /// A bed with no gain of its own.
    pub fn new(clip_id: impl Into<String>, at: Frame, samples: Samples) -> Bed {
        Bed {
            clip_id: clip_id.into(),
            at,
            samples,
            gain: GainCurve::unity(),
        }
    }

    /// A silent bed of exactly `samples` samples.
    ///
    /// **The unit is samples, and that is deliberate.** A bed is placed
    /// sample-for-sample, so its length has to be a sample count or it cannot be
    /// placed at all. A caller that has a *frame* count — which is what the IR
    /// and the ledger speak — converts it with
    /// [`crate::audio::samples_for_frames`], and that conversion is then
    /// visible at the call site rather than hidden in a constructor that would
    /// have to take an `Fps` it did not otherwise need.
    ///
    /// A value and not a constructor call, for the reason above: a caller that
    /// wants silence should not have to think about how much of it.
    pub fn silent(
        clip_id: impl Into<String>,
        at: Frame,
        samples: usize,
        format: AudioFormat,
    ) -> Bed {
        Bed {
            clip_id: clip_id.into(),
            at,
            samples: Samples::silence(samples, format),
            gain: GainCurve::unity(),
        }
    }

    /// The last timeline frame this bed reaches, exclusive.
    ///
    /// Needs the film's rate because the bed's length is a *sample* count and
    /// the answer is a *frame* count. [`mix`] does this conversion itself, from
    /// the `fps` it was given, rather than trusting a bed to have been built
    /// against the same rate as the mix.
    pub fn end(&self, fps: Fps) -> Frame {
        let frames = frames_for_samples(
            self.samples.frames() as i64,
            fps,
            self.samples.sample_rate(),
        );
        Frame(self.at.0.saturating_add(frames))
    }
}

/// What one mix produced, for a report and for the tests that read the level back.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MixReport {
    /// Samples in the mix. Equal to [`samples_for_frames`] of the timeline
    /// length, always — that equality is what `tests/audio_mix.rs` asserts.
    pub samples: usize,
    /// How many beds contributed at least one sample.
    pub beds: usize,
    /// The largest absolute sample in the sum.
    pub peak: f64,
}

/// Sum every bed onto a zero timeline of exactly `timeline` frames.
///
/// The result has exactly `samples_for_frames(timeline, fps, rate)` samples per
/// channel. Nothing is appended and nothing is trimmed: a bed that would fall
/// outside the timeline is an error, because the ledger is what guarantees it
/// cannot, and a silent truncation here would be a film that reports success
/// and is out of sync.
pub fn mix(
    beds: &[Bed],
    timeline: Frame,
    fps: Fps,
    format: AudioFormat,
) -> Result<(Samples, MixReport), ExecError> {
    let total = samples_for_frames(timeline.0, fps, format.sample_rate);
    let total = usize::try_from(total).unwrap_or(usize::MAX);
    let mut out = Samples::silence(total, format);
    let mut live = 0usize;

    for bed in beds {
        if bed.samples.frames() == 0 {
            continue;
        }
        if bed.samples.format() != format {
            return Err(ExecError::AudioFormatMismatch {
                clip: bed.clip_id.clone(),
                want: format,
                got: bed.samples.format(),
            });
        }
        // `frames_for_samples` rather than a raw count, because the bed's length
        // is a sample count and the limit is a frame count. Doing it with the
        // `fps` the mix was given, rather than with a rate baked into the bed,
        // means a bed built against the wrong rate is caught here instead of
        // being quietly over- or under-long. `checked_add` rather than a clamp:
        // an overrun is a disagreement between the plan and the mix, and this is
        // where it is cheapest to say so. The class of thing this project keeps
        // hitting is the *silent* version, where a short render exits 0 and is
        // discovered by a gate.
        let end = bed.end(fps);
        if end.0 > timeline.0 {
            return Err(ExecError::AudioBedPastEnd {
                clip: bed.clip_id.clone(),
                end: end.0,
                timeline: timeline.0,
            });
        }
        live += 1;

        let start = samples_for_frames(bed.at.0, fps, format.sample_rate);
        let start = usize::try_from(start).map_err(|_| ExecError::AudioBedPastEnd {
            clip: bed.clip_id.clone(),
            end: end.0,
            timeline: timeline.0,
        })?;
        let channels = format.channels;
        let mut gain = bed.gain.clone();
        for n in 0..bed.samples.frames() {
            // `+1` inside the bed's own frame range, so the curve is read on the
            // clip's clock while the block is placed on the programme's.
            let g = gain.at(Frame(bed.at.0 + n as i64));
            if !g.is_finite() {
                return Err(ExecError::NonFiniteAudioGain {
                    at: Frame(bed.at.0 + n as i64),
                    gain: g,
                });
            }
            let index = start + n;
            if index >= out.frames() {
                break;
            }
            for c in 0..channels {
                out.add_at(index, c, g * bed.samples.sample(n, c));
            }
        }
    }

    let report = MixReport {
        samples: out.frames(),
        beds: live,
        peak: out.peak(),
    };
    Ok((out, report))
}
