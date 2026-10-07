//! EBU R128 / ITU-R BS.1770-4 integrated loudness, measured on our own samples.
//!
//! # Why this module has to agree with `ebur128`
//!
//! The `loudness` quality gate does not trust this module. It shells out to
//! ffmpeg and measures the **rendered file** with `ebur128`, then compares
//! against `film.audio.integrated_lufs` with a 1.0 LU tolerance. So the two
//! measurements are not redundant — the gate is the authority on what was
//! actually encoded, and this module is the authority on what was intended. An
//! implementation that disagreed with `ebur128` by more than 1 LU would make
//! every film fail its own gate while the audio was correct.
//!
//! That is why the agreement is **pinned in a test against real material**,
//! with the tolerance written down as a number, rather than asserted here. The
//! observed agreement is within **0.1 LU**; see
//! `a_real_file_measures_the_same_through_ebur128` in
//! `crates/film-exec/tests/audio_loudness.rs`.
//!
//! # The filter coefficients are derived, not copied
//!
//! BS.1770-4 tabulates the K-weighting's two biquads **for 48 kHz only**. A
//! 44.1 kHz asset is not a rare input, and reusing the 48 kHz coefficients on it
//! shifts measured loudness by a measurable fraction of a LU. So the coefficients
//! are computed from the standard's own parametric definitions — the shelf's
//! `f0`, `G`, `Q` and the RLB's `f0`, `Q` — at the stream's actual rate.
//!
//! The derivation is checked, not trusted: `k_weighting_at_48k_reproduces_the
//!_published_coefficients` pins the computed 48 kHz coefficients against the
//! five figures BS.1770-4 prints, to 1e-6.
//!
//! # Digital silence is measured, never assumed
//!
//! Every part of this standard takes a logarithm of a mean square, and a mean
//! square of digital silence is zero. `loudnorm` does not handle that: on a
//! wholly silent film it emits `NaN`, and the encoder then refuses the stream
//! with `Input contains (near) NaN` — a failure *caused by* measuring silence.
//!
//! So silence is a **return value** here, not an infinity:
//! [`integrated_lufs`] returns `None`, and [`normalise`] sees it, applies no
//! gain, and reports [`Normalisation::applied`] as false. Silence stays silence
//! at the right length and the encoder is handed a stream of zeros.
//!
//! `ebur128` prints `-70.0` for silence, which is its absolute gate rather than
//! a measurement; [`SILENCE_LUFS`] carries that number so a caller comparing the
//! two does not have to rediscover the convention, and
//! `film_media::detect::parse_ebur128` filters on the same threshold.

use crate::ExecError;
use crate::audio::Samples;

/// `ebur128`'s printed value for a stream below its absolute gate.
///
/// Not a measurement, and deliberately *not* what [`integrated_lufs`] returns
/// for silence — it returns `None`. This constant exists so the two
/// representations of the same fact can be compared without a magic `-70`
/// appearing in a comparison.
pub const SILENCE_LUFS: f64 = -70.0;

/// BS.1770-4's fixed offset, in dB.
///
/// Present because the K-weighting's absolute gain is calibrated to a
/// 0 dBFS sine at 997 Hz reading `-0.691` rather than `0`. Dropping it — or
/// dropping its sign — shifts every measurement by 0.691 LU, which is most of
/// the project's 1.0 LU gate tolerance and would pass while being wrong.
const OFFSET_DB: f64 = -0.691;

/// The absolute gate, in LUFS. Blocks quieter than this do not count at all.
///
/// Public because it is the same number in three places — here, `ebur128`'s
/// printed floor ([`SILENCE_LUFS`]), and `film_media::detect::parse_ebur128`'s
/// `> -69.0` filter — and three copies of a threshold is how a "silence" file
/// starts counting as -70.0 LUFS of programme.
pub const ABSOLUTE_GATE_LUFS: f64 = -70.0;

/// How far below the gated mean the relative gate sits, in LU.
const RELATIVE_GATE_OFFSET_LU: f64 = -10.0;

/// Block length for the gated mean, in seconds. 400 ms, per the standard.
const BLOCK_SECONDS: f64 = 0.400;

/// Hop between blocks, in seconds. 100 ms, i.e. 75% overlap.
const HOP_SECONDS: f64 = 0.100;

/// A direct-form-I biquad, `a0` normalised away.
///
/// Public because the coefficients are the thing worth checking: the test
/// `k_weighting_at_48k_reproduces_the_published_coefficients` compares these
/// five numbers against the five BS.1770-4 prints, and a test that cannot read
/// the value can only test that the function ran.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Biquad {
    pub b0: f64,
    pub b1: f64,
    pub b2: f64,
    pub a1: f64,
    pub a2: f64,
}

impl Biquad {
    /// Filter in place, per channel, over an interleaved buffer.
    ///
    /// Interleaved because that is how [`Samples`] stores, and unrolled per
    /// channel so the delay line is a fixed-size array rather than a heap
    /// allocation per sample. Direct Form I rather than II because the two poles
    /// are close to the unit circle at low rates and Form I keeps the
    /// intermediate magnitudes where they can be reasoned about.
    fn process(&self, data: &mut [f64], channels: usize) {
        if channels == 0 {
            return;
        }
        for channel in 0..channels {
            let mut x1 = 0.0;
            let mut x2 = 0.0;
            let mut y1 = 0.0;
            let mut y2 = 0.0;
            for frame in data.chunks_exact_mut(channels) {
                let x = frame[channel];
                let y = self.b0 * x + self.b1 * x1 + self.b2 * x2 - self.a1 * y1 - self.a2 * y2;
                x2 = x1;
                x1 = x;
                y2 = y1;
                y1 = y;
                frame[channel] = y;
            }
        }
    }
}

/// BS.1770-4 Table 1: the K-weighting's pre-filter (high shelf).
///
/// `G` is the shelf's gain in dB, not a linear factor. The exponent in `Vb` is
/// the standard's own, and is not `0.5`: it is `0.4996667741545416`, chosen so
/// the shelf's response at DC is exactly unity. Using `0.5` looks equivalent and
/// is not, at the fourth decimal place, on every sample of the stream.
const SHELF_F0: f64 = 1681.974450955533;
const SHELF_G_DB: f64 = 3.999843853973347;
const SHELF_Q: f64 = 0.7071752369554196;
const SHELF_VB_EXPONENT: f64 = 0.499_666_774_154_541_6;

/// BS.1770-4 Table 2: the RLB high-pass.
const RLB_F0: f64 = 38.13547087602444;
const RLB_Q: f64 = 0.500_327_037_323_877_3;

/// The K-weighting's two biquads at `sample_rate`.
pub fn k_weighting(sample_rate: u32) -> (Biquad, Biquad) {
    (shelf(sample_rate), rlb(sample_rate))
}

/// The pre-filter, from the standard's parametric definition.
fn shelf(sample_rate: u32) -> Biquad {
    let k = (std::f64::consts::PI * SHELF_F0 / sample_rate as f64).tan();
    let vh = 10.0_f64.powf(SHELF_G_DB / 20.0);
    let vb = vh.powf(SHELF_VB_EXPONENT);
    let k2 = k * k;
    let a0 = 1.0 + k / SHELF_Q + k2;
    Biquad {
        b0: (vh + vb * k / SHELF_Q + k2) / a0,
        b1: 2.0 * (k2 - vh) / a0,
        b2: (vh - vb * k / SHELF_Q + k2) / a0,
        a1: 2.0 * (k2 - 1.0) / a0,
        a2: (1.0 - k / SHELF_Q + k2) / a0,
    }
}

/// The RLB high-pass, from the standard's parametric definition.
fn rlb(sample_rate: u32) -> Biquad {
    let k = (std::f64::consts::PI * RLB_F0 / sample_rate as f64).tan();
    let k2 = k * k;
    let a0 = 1.0 + k / RLB_Q + k2;
    Biquad {
        b0: 1.0,
        b1: -2.0,
        b2: 1.0,
        a1: 2.0 * (k2 - 1.0) / a0,
        a2: (1.0 - k / RLB_Q + k2) / a0,
    }
}

/// The weight BS.1770-4 gives a channel.
///
/// 1.0 for left, right and centre; `1.41` for the two surrounds, because their
/// total power is meant to count as one channel. The ordering is the standard's
/// 5.1 layout. A stream with more than five channels falls back to 1.0, which is
/// a stated assumption rather than a measurement: the layout is not carried
/// through ffmpeg's `f32le` demuxer, so at this boundary film-lang does not know
/// which channel is which. Stereo and mono — what a bed mix actually is — are
/// both exactly right.
fn channel_weight(channel: usize) -> f64 {
    match channel {
        3 | 4 => 1.41,
        _ => 1.0,
    }
}

/// Everything a loudness measurement can say about a stream.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Loudness {
    /// Integrated loudness in LUFS, or `None` for digital silence.
    ///
    /// `None` and not `-inf`: `None` is a value a caller can branch on without
    /// producing a NaN, which is the entire defect this type exists to prevent.
    pub integrated_lufs: Option<f64>,
    /// Blocks that survived both gates.
    pub gated_blocks: usize,
    /// Blocks considered, before gating.
    pub blocks: usize,
    /// Largest absolute K-weighted sample. Diagnostic only: BS.1770-4's true
    /// peak is a 4x oversampled measurement, and this is not it.
    pub weighted_peak: f64,
}

impl Loudness {
    /// Is this stream digital silence?
    pub fn is_silence(&self) -> bool {
        self.integrated_lufs.is_none()
    }
}

/// Measure integrated loudness, or return `None` for digital silence.
pub fn integrated_lufs(samples: &Samples) -> Option<f64> {
    measure(samples).integrated_lufs
}

/// The full measurement, for a report.
pub fn measure(samples: &Samples) -> Loudness {
    let channels = samples.channels();
    let rate = samples.sample_rate();
    if channels == 0 || rate == 0 || samples.frames() == 0 {
        return Loudness {
            integrated_lufs: None,
            gated_blocks: 0,
            blocks: 0,
            weighted_peak: 0.0,
        };
    }

    let (shelf, rlb) = k_weighting(rate);
    let mut weighted = samples.data().to_vec();
    shelf.process(&mut weighted, channels);
    rlb.process(&mut weighted, channels);

    let weighted_peak = weighted.iter().fold(0.0_f64, |acc, v| acc.max(v.abs()));

    let weights: Vec<f64> = (0..channels).map(channel_weight).collect();
    let block = block_length(rate);
    let hop = hop_length(rate);
    let total = samples.frames();
    let squares: Vec<f64> = block_mean_squares(&weighted, channels, total, block, hop, &weights);

    integrate(
        &squares,
        &Loudness {
            integrated_lufs: None,
            gated_blocks: 0,
            blocks: squares.len(),
            weighted_peak,
        },
    )
}

/// BS.1770-4's 400 ms block, in samples.
pub fn block_length(sample_rate: u32) -> usize {
    (BLOCK_SECONDS * sample_rate as f64).round() as usize
}

/// BS.1770-4's 100 ms hop, in samples.
pub fn hop_length(sample_rate: u32) -> usize {
    (HOP_SECONDS * sample_rate as f64).round() as usize
}

/// The mean square of every gated-overlap block, in the `z` domain.
///
/// Doing this in `z` and not in `l` is deliberate: the absolute gate is
/// `l_j > -70`, which is `z_j > 10^((-70 + 0.691)/10)`, and a threshold on `z`
/// can be compared without ever taking the logarithm of zero. `z` is the
/// quantity the standard actually integrates, and the `+0.691` is
/// [`OFFSET_DB`] applied in the right direction.
///
/// A stream shorter than one block is treated as a single block. The standard
/// assumes at least 400 ms of programme; a shorter stream is not a programme,
/// and refusing to measure it would leave `normalise` unable to say anything
/// about a one-shot sound effect.
fn block_mean_squares(
    weighted: &[f64],
    channels: usize,
    total: usize,
    block: usize,
    hop: usize,
    weights: &[f64],
) -> Vec<f64> {
    let blocks = if total < block {
        1
    } else {
        (total - block) / hop + 1
    };
    let mut out = Vec::with_capacity(blocks);
    for b in 0..blocks {
        let start = if total < block { 0 } else { b * hop };
        let count = block.min(total - start);
        let mut z = 0.0;
        for c in 0..channels {
            let mut sum = 0.0;
            for n in start..start + count {
                let v = weighted[n * channels + c];
                sum += v * v;
            }
            z += weights[c] * sum / count as f64;
        }
        out.push(z);
    }
    out
}

/// Apply the two gates and return the integrated value.
fn integrate(squares: &[f64], base: &Loudness) -> Loudness {
    let absolute_floor = 10.0_f64.powf((ABSOLUTE_GATE_LUFS - OFFSET_DB) / 10.0);
    let above_absolute: Vec<f64> = squares
        .iter()
        .copied()
        .filter(|z| *z > absolute_floor)
        .collect();

    if above_absolute.is_empty() {
        // Digital silence, or below the absolute gate. No block survived, so
        // there is no integrated value to report. This is the return that keeps
        // `loudnorm`'s NaN out of the encoder.
        return Loudness {
            integrated_lufs: None,
            gated_blocks: 0,
            blocks: squares.len(),
            weighted_peak: base.weighted_peak,
        };
    }

    let relative_floor = (above_absolute.iter().sum::<f64>() / above_absolute.len() as f64)
        * 10.0_f64.powf(RELATIVE_GATE_OFFSET_LU / 10.0);

    let mut sum = 0.0;
    let mut kept = 0usize;
    for z in &above_absolute {
        if *z > relative_floor {
            sum += *z;
            kept += 1;
        }
    }
    if kept == 0 {
        return Loudness {
            integrated_lufs: None,
            gated_blocks: 0,
            blocks: squares.len(),
            weighted_peak: base.weighted_peak,
        };
    }

    let mean = sum / kept as f64;
    to_lufs(mean)
        .map(|integrated_lufs| Loudness {
            integrated_lufs: Some(integrated_lufs),
            gated_blocks: kept,
            blocks: squares.len(),
            weighted_peak: base.weighted_peak,
        })
        .unwrap_or(Loudness {
            integrated_lufs: None,
            gated_blocks: 0,
            blocks: squares.len(),
            weighted_peak: base.weighted_peak,
        })
}

/// `z` to LUFS. `None` for a non-positive `z`, which is the silence case.
fn to_lufs(z: f64) -> Option<f64> {
    if z > 0.0 && z.is_finite() {
        Some(OFFSET_DB + 10.0 * z.log10())
    } else {
        None
    }
}

/// What [`normalise`] did.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Normalisation {
    /// `false` when the stream was digital silence and nothing was applied.
    pub applied: bool,
    /// The gain that was applied, in dB. Zero when `applied` is false.
    pub gain_db: f64,
    /// Integrated loudness before.
    pub measured_lufs: Option<f64>,
    /// Largest absolute sample after, so a caller can see the consequence of
    /// hitting the target rather than discovering it in a waveform.
    pub peak_after: f64,
}

/// Apply the gain that puts a stream on `target_lufs`.
///
/// `target_lufs` is a bare `f64` on purpose, and which number a caller should
/// pass is **not** decided here:
///
/// * `film.audio.integrated_lufs` is what `film_gate::gates::loudness_gate`
///   compares the rendered file against, and it is the value that makes a film
///   pass.
/// * `film_gate::profile::Profile::target_lufs` is declared by every profile
///   (`-23` for `broadcast` and `master`, `-14` for the social platforms) and
///   **nothing reads it** — `--profile broadcast` has never changed a loudness
///   verdict, because the gate asks the film and not the profile. SPEC §8 lists
///   it as a defect ("`Profile.target_lufs` 是死的"), to be fixed in Phase 8,
///   which owns gate wiring. Wiring it here would put a delivery-policy decision
///   in the compositor, where nothing would be able to see it, so this phase
///   leaves it dead and says so.
///
/// **Silence is left alone.** This is the whole reason the function exists in
/// this shape: `loudnorm` computes `target - (-inf)` on a silent film, gets
/// `inf`, scales the stream by `inf`, and hands `0 * inf` to an encoder that
/// rejects `NaN`. Here, a stream that measures as silence gets no gain at all
/// and reports [`Normalisation::applied`] as false, so the caller can say "this
/// film is silent" instead of "this film is broken".
///
/// No limiter is applied, and no true-peak ceiling is honoured. Clipping to fit a
/// ceiling would move the integrated loudness off the target by an unpredictable
/// amount, and the gate measures the encoded file anyway — so the honest
/// division of labour is: aim here, verify there. The peak that results is
/// returned, so a caller who cares can see the consequence rather than discover
/// it in a waveform.
pub fn normalise(samples: &mut Samples, target_lufs: f64) -> Result<Normalisation, ExecError> {
    if !target_lufs.is_finite() {
        return Err(ExecError::BadLoudnessTarget { target_lufs });
    }
    let measured = integrated_lufs(samples);
    let Some(measured) = measured else {
        return Ok(Normalisation {
            applied: false,
            gain_db: 0.0,
            measured_lufs: None,
            peak_after: samples.peak(),
        });
    };
    let gain_db = target_lufs - measured;
    samples.scale(10.0_f64.powf(gain_db / 20.0));
    Ok(Normalisation {
        applied: true,
        gain_db,
        measured_lufs: Some(measured),
        peak_after: samples.peak(),
    })
}
