//! Audio, in the f64 sample domain, end to end (SPEC C16).
//!
//! C16 is one sentence and it removes FFmpeg's whole audio graph: *audio
//! completes all mixing in the f64 sample domain, in `audio/mix.rs`, before
//! encoding.* Every filter the old renderer built with `-af` — `atrim`, `atempo`,
//! `adelay`, `amix`, `loudnorm`, `volume`, `afade` — is a decision this crate
//! now makes itself, on samples it has already decoded, and FFmpeg is left with
//! nothing but the codec.
//!
//! # The order of the operations
//!
//! ```text
//! decode -> trim -> stretch -> automate -> mix -> normalise -> encode
//! ```
//!
//! It is not arbitrary. Three of those steps are only correct *before* the one
//! that follows, and the old pipeline got two of them wrong:
//!
//! * **Stretch before mix.** A time-domain stretch is a decision about *where*
//!   a waveform's energy sits, and it is made against the source. Deferring it
//!   to the encoder would mean stretching an already-summed bed, where the
//!   result depends on what else was mixed in.
//! * **Mix before normalise.** Loudness is a property of the *sum*. Normalising
//!   each bed and then summing is not the same number, and it is the same class
//!   of error as averaging the mix — see [`mix`].
//! * **All of it before encode.** Once samples are 16-bit integers in a codec,
//!   a gain of `0.5` is not `0.5`, it is a rounding that depends on the signal.
//!   Measuring after encode is still the *gate's* job, because the gate reads a
//!   file; but the arithmetic that hits the target has to happen here.
//!
//! # What is deliberately not here
//!
//! * **Resampling.** [`Samples`] carries one `sample_rate` and the mix refuses a
//!   bed that disagrees rather than quietly picking one. The IR has no sample-rate
//!   field per clip, so there is nothing to resample *from*.
//! * **A limiter.** [`loudness::normalise`] applies the gain that hits the
//!   target and reports the peak it produced. Clipping the result to fit a
//!   ceiling would move the integrated loudness away from the target by an
//!   amount nobody can predict, and the loudness gate re-measures the encoded
//!   file anyway — the gate is the authority, not this function.
//!
//! # Where this plugs in
//!
//! [`mixdown::mixdown`] is the seam. It takes a [`crate::plan::Plan`]'s
//! [`crate::plan::AudioBed`]s, resolves each one that overlaps a render window,
//! and sums them into exactly one window of samples. Two things it is careful
//! about and that are worth stating where they are decided:
//!
//! * **The window's origin.** A range render of `[a, b)` does not start at
//!   timeline frame zero, and a bed is placed at its position *relative to that
//!   origin*. Getting this wrong is the same defect SPEC §8 records for the old
//!   range render, in the other direction: every finding attached to a
//!   plausible-looking and entirely wrong instant.
//! * **The order.** Decode, then stretch, then gain, then sum, then normalise —
//!   and every one of those is before the codec, which is C16's whole sentence.

pub mod automation;
pub mod codec;
pub mod loudness;
pub mod mix;
pub mod mixdown;
pub mod stretch;

use film_ir::Fps;
use serde::{Deserialize, Serialize};

pub use automation::GainCurve;
pub use loudness::{ABSOLUTE_GATE_LUFS, Loudness, SILENCE_LUFS, integrated_lufs, normalise};
pub use mix::{Bed, MixReport, mix};
pub use mixdown::Mixdown;
pub use stretch::{Stretch, stretch};

/// How many samples a second, and how many of them are interleaved per frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioFormat {
    pub sample_rate: u32,
    pub channels: usize,
}

impl AudioFormat {
    /// ffmpeg's own default rate for decoded audio, used when the IR does not
    /// say otherwise. Not a preference: it is the rate BS.1770's published
    /// filter coefficients are tabulated for, so a mix that does not name a
    /// rate lands on the one whose loudness numbers are checkable against the
    /// standard rather than against a re-derivation.
    pub const DEFAULT_RATE: u32 = 48_000;

    pub const fn new(sample_rate: u32, channels: usize) -> AudioFormat {
        AudioFormat {
            sample_rate,
            channels,
        }
    }

    /// ffmpeg's channel count, spelled as a `-ac` argument.
    pub fn ac_argument(&self) -> String {
        self.channels.to_string()
    }
}

impl Default for AudioFormat {
    fn default() -> AudioFormat {
        AudioFormat::new(AudioFormat::DEFAULT_RATE, 2)
    }
}

impl std::fmt::Display for AudioFormat {
    /// `48000 Hz 2ch`, the spelling a measurement report uses.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} Hz {}ch", self.sample_rate, self.channels)
    }
}

/// A block of audio as `f64` samples, interleaved.
///
/// `f64` is not a preference. It is SPEC C16's "the f64 sample domain", and it
/// is the domain the arithmetic in [`loudness`] and [`stretch`] needs: an EBU
/// R128 measurement spans 400 ms of mean square, where 16-bit quantisation
/// noise is not negligible against a fade's own noise floor, and a 19-bed sum
/// accumulates 19 quantisation errors per sample.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Samples {
    sample_rate: u32,
    channels: usize,
    /// `frames() * channels()` samples, interleaved.
    data: Vec<f64>,
}

impl Samples {
    /// `frames` of digital silence at `format`.
    ///
    /// **Silence is zeros of a declared length, never an absent stream.** A
    /// silent clip still has to occupy its slot on the timeline, because the
    /// picture is what defines the film's length: drop a silent clip's stream
    /// and everything after it slides earlier, and the result is a film whose
    /// audio drifts away from its own picture with no error anywhere. The
    /// length is the whole point of this constructor.
    pub fn silence(frames: usize, format: AudioFormat) -> Samples {
        Samples {
            sample_rate: format.sample_rate,
            channels: format.channels,
            data: vec![0.0; frames * format.channels],
        }
    }

    /// Take ownership of interleaved samples.
    pub fn from_interleaved(data: Vec<f64>, format: AudioFormat) -> Samples {
        Samples {
            sample_rate: format.sample_rate,
            channels: format.channels,
            data,
        }
    }

    /// One sample per channel, from a mono or stereo byte block.
    ///
    /// `bytes` is little-endian `f32`, the format ffmpeg's `f32le` demuxer
    /// writes, widened to `f64` on the way in. Widening at the decode boundary
    /// rather than after mixing is what keeps every later operation in the one
    /// domain C16 names.
    pub fn from_f32le(bytes: &[u8], format: AudioFormat) -> Samples {
        let data = bytes
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]) as f64)
            .collect();
        Samples::from_interleaved(data, format)
    }

    /// Interleaved samples as little-endian `f32`, for the encoder.
    ///
    /// The narrowing is the *only* place a sample leaves `f64`, and it is
    /// explicitly **not** clipped: an out-of-range value is real information
    /// about the mix, and silently clamping it here would hide a bed that is
    /// genuinely too loud until the codec's own clipper produces the
    /// distortion. [`Samples::peak`] is how a caller checks first.
    pub fn to_f32le(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.data.len() * 4);
        for value in &self.data {
            out.extend_from_slice(&(*value as f32).to_le_bytes());
        }
        out
    }

    /// Sample positions, one per channel.
    pub fn frames(&self) -> usize {
        // A zero-channel buffer has no positions rather than an infinite number of
        // them, and `checked_div` says which it is without a branch the optimiser
        // has to reason about.
        self.data.len().checked_div(self.channels).unwrap_or(0)
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn format(&self) -> AudioFormat {
        AudioFormat::new(self.sample_rate, self.channels)
    }

    pub fn data(&self) -> &[f64] {
        &self.data
    }

    pub fn data_mut(&mut self) -> &mut [f64] {
        &mut self.data
    }

    /// One sample, in the interleaved domain. `0.0` past the end, so a caller
    /// looping over a longer span reads silence rather than panicking.
    pub fn sample(&self, frame: usize, channel: usize) -> f64 {
        self.data
            .get(frame * self.channels + channel)
            .copied()
            .unwrap_or(0.0)
    }

    /// Add into one sample. Out-of-range writes are dropped, which is what keeps
    /// a bed that overruns the timeline from growing the mix past its length.
    pub fn add_at(&mut self, frame: usize, channel: usize, value: f64) {
        if let Some(slot) = self.data.get_mut(frame * self.channels + channel) {
            *slot += value;
        }
    }

    pub fn seconds(&self) -> f64 {
        if self.sample_rate == 0 {
            0.0
        } else {
            self.frames() as f64 / self.sample_rate as f64
        }
    }

    /// The largest absolute sample value, over every channel.
    pub fn peak(&self) -> f64 {
        self.data.iter().fold(0.0_f64, |acc, v| acc.max(v.abs()))
    }

    /// Is every sample exactly zero?
    ///
    /// An exact test on purpose, and the reason is [`loudness`]: `loudnorm` on
    /// a wholly silent film computes `10*log10(0/0)`, emits NaN, and the encoder
    /// then refuses the stream with `Input contains (near) NaN`. Silence has to
    /// be *measured* here so that the loudness path can recognise it and decline
    /// to normalise it, rather than inferring it from "the result looked odd".
    pub fn is_digital_silence(&self) -> bool {
        self.data.iter().all(|v| *v == 0.0)
    }

    /// Multiply every sample by `gain`.
    pub fn scale(&mut self, gain: f64) {
        for value in &mut self.data {
            *value *= gain;
        }
    }
}

/// How many samples a whole number of timeline frames occupies, rounded half
/// away from zero.
///
/// **The frame is the unit (SPEC C1), and this is the only place a frame count
/// becomes a sample count.** It is `i128` throughout, so the same film places
/// the same sample at the same index on every machine — a conversion through
/// `f64` would put 24 fps and 48 kHz one sample apart depending on the rounding
/// mode, which is precisely a C3 violation expressed as 1/48000 s of audio
/// sliding under the picture.
///
/// The rounding is half away from zero for the same reason
/// [`crate::numeric::delay_millis`] rounds half up: truncation biases
/// every clip half a sample early, and across a film with many clips those
/// biases do not cancel.
pub fn samples_for_frames(frames: i64, fps: Fps, sample_rate: u32) -> i64 {
    if frames <= 0 {
        return 0;
    }
    let scaled = frames as i128 * sample_rate as i128 * fps.den as i128;
    let divisor = fps.num as i128;
    if divisor <= 0 {
        return 0;
    }
    let quotient = scaled.div_euclid(divisor);
    let rounded = if scaled.rem_euclid(divisor) * 2 >= divisor {
        quotient + 1
    } else {
        quotient
    };
    i64::try_from(rounded).unwrap_or(i64::MAX)
}

/// The inverse of [`samples_for_frames`]: how many whole frames a sample count
/// covers, rounded half away from zero.
///
/// Used to measure drift. `av_drift` in the old code compared an ffmpeg-reported
/// duration against a frame count, and those two numbers are not measured on
/// the same clock; this converts on the film's own integer clock so a drift
/// report is a statement about samples, not about a demuxer's rounding.
pub fn frames_for_samples(samples: i64, fps: Fps, sample_rate: u32) -> i64 {
    if samples <= 0 {
        return 0;
    }
    let scaled = samples as i128 * fps.num as i128;
    let divisor = sample_rate as i128 * fps.den as i128;
    if divisor <= 0 {
        return 0;
    }
    let quotient = scaled.div_euclid(divisor);
    let rounded = if scaled.rem_euclid(divisor) * 2 >= divisor {
        quotient + 1
    } else {
        quotient
    };
    i64::try_from(rounded).unwrap_or(i64::MAX)
}

/// Which timeline frame a sample **falls in**.
///
/// A different question from [`frames_for_samples`], and it needs a different
/// rounding, which is why it is a separate function rather than a flag.
///
/// [`frames_for_samples`] answers "how long is this", and rounds half away from
/// zero so that a span of `n + 0.5` frames measures as `n + 1`. This one
/// answers "which frame is this sample part of", and **floors**, because a sample
/// 20 ms into a frame is in that frame and not the next one. Rounding here
/// would put every boundary half a frame early: at 24 fps / 48 kHz, sample 1000
/// would belong to frame 1 and sample 1999 would still be in frame 0, so a gain
/// envelope would start moving 20.8 ms before the frame it belongs to, and a
/// fade would begin early on every single clip.
///
/// `n * fps.num / (rate * fps.den)`, floored, on `i128`.
pub fn frame_of_sample(n: i64, fps: Fps, sample_rate: u32) -> i64 {
    if n <= 0 {
        return 0;
    }
    let scaled = n as i128 * fps.num as i128;
    let divisor = sample_rate as i128 * fps.den as i128;
    if divisor <= 0 {
        return 0;
    }
    i64::try_from(scaled.div_euclid(divisor)).unwrap_or(i64::MAX)
}

/// Milliseconds, for a drift figure a person can read.
pub fn millis(samples: i64, sample_rate: u32) -> f64 {
    if sample_rate == 0 {
        0.0
    } else {
        samples as f64 * 1000.0 / sample_rate as f64
    }
}
