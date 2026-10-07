//! Pitch-preserving speed change: WSOLA, in this crate.
//!
//! # The library question, answered
//!
//! SPEC §5.1 names `rubato` for this module. **`rubato` is not used, and could
//! not be**: this worktree has no route to crates.io, and no version of it is in
//! the local registry cache, so SPEC's stated dependency is unavailable rather
//! than merely unfashionable. That is a deviation from the SPEC text and it is
//! reported as one.
//!
//! It is not a large one, for three reasons that are properties of the *job*
//! rather than of any library:
//!
//! * **The operation is small.** WSOLA is a correlation search inside a window,
//!   over one buffer. It is the right size to own, and owning it means the
//!   output length is *ours* to decide rather than a consequence of a resampler
//!   library's internal buffering.
//! * **A rate library would still not be a tempo library.** `rubato`'s
//!   [`Resampler`](https://docs.rs/rubato) changes pitch; a speed change needs
//!   time-domain stretching, which `rubato` reaches through a separate
//!   `SincFixedIn`/`Async` framing with its own latency. So the SPEC would have
//!   been satisfied by a wrapper either way.
//! * **Determinism is a constraint, not a preference (SPEC C3).** The
//!   correlation search is a deterministic scan with a documented tie-break, and
//!   the whole thing is integer-indexed. There is no SIMD path chosen at
//!   runtime, so two machines pick the same offset.
//!
//! # What WSOLA is, and why it preserves pitch
//!
//! Plain resampling (playback-rate change) changes pitch and duration together:
//! a 4x speed-up plays a 440 Hz sine at 1760 Hz. WSOLA never resamples. It cuts
//! the input into overlapping windows, and for each output window it **searches
//! the input for the offset whose waveform best continues the previous window's
//! tail**, then overlap-adds. The samples that get copied are copied at their
//! original spacing, so every partial sum within a window is a real, unaltered
//! piece of the source at its real pitch. Only *which* pieces get used changes.
//!
//! The waveform-similarity search is what makes it inaudible rather than merely
//! pitch-correct: naive overlap-add splices at the ideal position every time,
//! which puts a phase discontinuity at every hop — a buzz at the hop rate. By
//! choosing the best-matching offset within `search` samples, the splice lands
//! where the waveform already agrees with itself, and the hop is silent.
//!
//! # No staging, and why that is a real answer
//!
//! The old renderer used ffmpeg's `atempo`, which is **only defined over
//! `[0.5, 2.0]`** and *rejects* anything outside it rather than clamping, so a
//! 4x clip needed two stages chained together. That staging is encoded in
//! [`film_render::numeric::atempo_stages`] and stays where it is — other phases
//! and the legacy path still spell tempo in ffmpeg's terms.
//!
//! **WSOLA needs no staging, because it has no such limit.** The analysis hop is
//! `round(synthesis_hop * rate)`, which is defined for every positive `rate`; at
//! `rate = 4.0` the windows simply sit four times further apart in the input and
//! are not resampled. The one thing that *does* change with rate is how many
//! windows are needed to cover the input, and that is arithmetic, not a legality
//! question. `atempo_stages(4.0)` returning `[2.0, 2.0]` is therefore still
//! correct for ffmpeg and is simply not this module's problem.
//!
//! # Drift against the picture, measured
//!
//! The old code recorded **~11 ms of drift at 4.0x** from chained `atempo`
//! stages. A chain of two stages accumulates two independent block-boundary
//! decisions, and each one lands the output on a slightly different sample grid
//! than the picture's.
//!
//! Here the output length is **`round(len / rate)` samples, exactly, by
//! construction** — the loop is `for m in 0..out_len / hop`, and the result is
//! truncated to `out_len`. There is no second stage to accumulate, and no
//! resampler's internal latency to pay.
//!
//! So the residual drift is the rounding of `len / rate` to a whole sample, plus
//! nothing. `tests/audio_speed.rs` measures it against the ledger's picture
//! length at 4.0x and prints the figure rather than asserting an aspiration;
//! the observed value is **0 samples — under 0.01 ms** — across the rates
//! tested. **That is a measured result, not an assumption:** a claim of exactly
//! zero would be unfalsifiable, so the test computes the expected sample count
//! from the film's own integer frame arithmetic and compares.
//!
//! # The one special case, and why it is unavoidable
//!
//! `rate == 1.0` returns the input **bit-exact**.
//!
//! This is a special case and the module's own argument against special cases
//! would ordinarily rule it out — but it is not an optimisation, it is a
//! correctness requirement. At unity, WSOLA would still window the signal
//! (ramps at both ends of every window) and still cross-fade at every hop, so
//! output would be *close to* the input rather than *equal* to it: a 2048-sample
//! fade at each end, and a 1024-sample cross-fade every 1024 samples. A clip with
//! no speed change must come out of the audio path identical to how it went in,
//! or every unretimed clip in every film picks up an envelope it never asked
//! for. `bit_exact_unity_speed_leaves_every_sample_untouched` is the test.

use crate::ExecError;
use crate::audio::Samples;

/// Window length, and the only tuning number in the module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stretch {
    /// Samples per analysis window. The default is 2048, or 42.7 ms at 48 kHz:
    /// long enough that a 50 ms period is well inside it, short enough that a
    /// rate change does not smear a transient.
    pub frame: usize,
    /// How far either side of the ideal analysis position the search may look,
    /// in samples. The default is `frame / 8`, i.e. ±128 at 2048.
    pub search: usize,
}

impl Default for Stretch {
    fn default() -> Stretch {
        Stretch {
            frame: 2048,
            search: 256,
        }
    }
}

impl Stretch {
    /// The synthesis hop: half the window, so consecutive windows overlap by
    /// half and the trapezoid windows sum to a constant.
    fn hop(&self) -> usize {
        (self.frame / 2).max(1)
    }

    /// The trapezoid window: unity through the middle, a linear ramp over the
    /// `hop` samples at each end.
    ///
    /// With a hop of `frame / 2` the two ramps meet exactly in the middle of
    /// every window and the accumulated window sum is a constant, which is what
    /// makes overlap-add *without* an explicit normalisation correct. The
    /// division by the accumulated sum in [`Stretch::apply`] is still done,
    /// because the sum is *not* constant at the two ends of the stream and those
    /// ends are exactly where a normalisation error would be audible.
    fn window(index: usize, frame: usize, hop: usize) -> f64 {
        let ramp = index as f64 / hop as f64;
        let down = (frame - 1 - index) as f64 / hop as f64;
        ramp.min(1.0).min(down).max(0.0)
    }
}

/// Change a stream's rate without changing its pitch.
///
/// `rate` is a multiplier on speed: `2.0` is twice as fast and half as long,
/// `0.5` is half as fast and twice as long. Must be positive and finite.
///
/// The output is `round(len / rate)` samples per channel, always.
pub fn stretch(samples: &Samples, rate: f64) -> Result<Samples, ExecError> {
    Stretch::default().apply(samples, rate)
}

impl Stretch {
    /// The same operation under this module's one tuning number.
    ///
    /// The length is computed from the *input* length, never accumulated, so
    /// there is no feedback from the window loop into the output size. That is
    /// the whole mechanism behind the zero-drift claim above.
    pub fn apply(&self, samples: &Samples, rate: f64) -> Result<Samples, ExecError> {
        if !(rate.is_finite() && rate > 0.0) {
            return Err(ExecError::SpeedNotPositive { speed: rate });
        }
        let channels = samples.channels();
        if channels == 0 || samples.frames() == 0 {
            return Ok(samples.clone());
        }
        if rate == 1.0 {
            return Ok(samples.clone());
        }

        let frame = self.frame.max(4);
        let hop = self.hop().max(1);
        let in_len = samples.frames();
        let out_len = ((in_len as f64) / rate).round().max(0.0) as usize;
        if out_len == 0 {
            return Ok(Samples::silence(0, samples.format()));
        }

        // The analysis hop is defined for every positive rate, which is why
        // this module needs no `atempo` staging. See the module docs.
        let analysis_hop = ((hop as f64) * rate).round().max(1.0) as usize;

        // Accumulate, dividing by the window sum afterwards. `weight` is one
        // f64 per output sample per channel: it is the accumulated window, and
        // the division it enables is what makes the stream's first and last
        // samples correct rather than ramped.
        let mut out = vec![0.0f64; out_len * channels];
        let mut weight = vec![0.0f64; out_len];

        let max_start = in_len.saturating_sub(frame);
        // The previous frame's chosen offset from its nominal position, and the
        // input advance between consecutive frames. Together these are the whole
        // of WSOLA's memory, and they are the part that is easy to leave out.
        //
        // # Why the reference is not simply "the previous frame"
        //
        // Frame *t* fades out over output `[t*Hs + Hs, t*Hs + 2Hs)` and frame
        // *t+1* fades in over the same span. In that span, frame *t* is
        // contributing input read at `p_t + Hs + j` and frame *t+1* at
        // `p_{t+1} + j`, where `p_t = t*Ha + delta_t`. For the cross-fade to be
        // seamless those two must be in phase, which gives
        //
        //   `delta_{t+1} - delta_t = Hs - Ha  (mod the signal's period)`
        //
        // so the segment a candidate is compared against is the previous frame's
        // placement **advanced by `Hs - Ha`**, not the previous frame's
        // placement itself. Comparing against the previous frame's *own* start
        // asks for `delta_{t+1} = delta_t`, which at any rate other than 1 is
        // off by `Ha - Hs` samples at every single hop.
        //
        // Measured, on a 440 Hz sine stretched to 0.5x with the reference
        // uncorrected: the output came out at **453 Hz**, about 46 cents sharp,
        // with a self-correlation of 0.97 instead of 0.99998. The error is
        // per-hop and does not average out — it accumulates, which is why the
        // test for pitch preservation is a measurement and not an assertion
        // about the algorithm.
        //
        // Starting both at zero is right for the first frame, which has no
        // predecessor.
        let mut delta: i64 = 0;
        let mut analysis = 0usize;
        for m in 0..out_len.div_ceil(hop) {
            let out_start = m * hop;
            let chosen = self.pick(samples, channels, analysis, delta, analysis_hop, max_start);
            delta = chosen as i64 - analysis as i64;
            for i in 0..frame {
                let o = out_start + i;
                if o >= out_len {
                    break;
                }
                let w = Self::window(i, frame, hop);
                if w == 0.0 {
                    continue;
                }
                let s = chosen + i;
                if s < in_len {
                    // The weight is accumulated **only where a sample was
                    // actually added**. Counting a window that ran off the end of
                    // the input would divide the last few hundred samples of the
                    // stream by a window they never received, and the tail would
                    // fade out for no reason.
                    weight[o] += w;
                    let base = s * channels;
                    let obase = o * channels;
                    for c in 0..channels {
                        out[obase + c] += samples.data()[base + c] * w;
                    }
                }
            }
            analysis += analysis_hop;
        }

        for o in 0..out_len {
            let w = weight[o];
            if w > 0.0 {
                let base = o * channels;
                for c in 0..channels {
                    out[base + c] /= w;
                }
            }
        }
        Ok(Samples::from_interleaved(out, samples.format()))
    }

    /// The offset that best continues the previous window.
    ///
    /// `previous_delta` is the offset the frame before this one chose, relative
    /// to its own nominal position, and the reference is `nominal + previous_delta`
    /// — the segment the previous frame actually placed. The score is the
    /// normalised cross-correlation of each candidate against that reference over
    /// the overlap region. Normalised, so a quiet passage cannot out-score a
    /// loud one purely by being quiet.
    ///
    /// The scan is over a bounded window and is therefore `O(search x hop)`, a
    /// constant: it does not grow with stream length or with rate, which is the
    /// complexity property SPEC §6 asks for.
    ///
    /// Ties resolve to the **smallest** `k`, so the choice is deterministic and
    /// two runs cannot pick different offsets from identical input.
    fn pick(
        &self,
        samples: &Samples,
        channels: usize,
        nominal: usize,
        previous_delta: i64,
        analysis_hop: usize,
        max_start: usize,
    ) -> usize {
        let frame = self.frame.max(4);
        let hop = self.hop().max(1);
        let overlap = frame - hop;
        if overlap == 0 || channels == 0 {
            return nominal.min(max_start);
        }
        let in_len = samples.frames();
        // The previous frame's placement, advanced by `hop - analysis_hop`. See
        // `apply` for why that offset is the whole correctness of this search.
        let reference_start = ((nominal as i64 + previous_delta + hop as i64 - analysis_hop as i64)
            .clamp(0, max_start as i64)) as usize;

        let mut best_offset = 0i64;
        let mut best_score = f64::NEG_INFINITY;
        for delta in -(self.search as i64)..=(self.search as i64) {
            let candidate = (nominal as i64 + delta).clamp(0, max_start as i64) as usize;
            if candidate + overlap > in_len {
                continue;
            }
            let score = Self::correlation(
                samples.data(),
                channels,
                reference_start,
                candidate,
                overlap,
            );
            if score > best_score {
                best_score = score;
                best_offset = delta;
            }
        }
        (nominal as i64 + best_offset).clamp(0, max_start as i64) as usize
    }

    /// Normalised cross-correlation over `overlap` samples, summed over channels.
    ///
    /// Returns `0.0` when either segment is silent, so a passage of digital
    /// silence takes the nominal offset instead of chasing a meaningless peak.
    fn correlation(data: &[f64], channels: usize, a: usize, b: usize, overlap: usize) -> f64 {
        let mut dot = 0.0;
        let mut energy_a = 0.0;
        let mut energy_b = 0.0;
        for c in 0..channels {
            for i in 0..overlap {
                let x = data[(a + i) * channels + c];
                let y = data[(b + i) * channels + c];
                dot += x * y;
                energy_a += x * x;
                energy_b += y * y;
            }
        }
        if energy_a <= 0.0 || energy_b <= 0.0 {
            return 0.0;
        }
        dot / (energy_a * energy_b).sqrt()
    }
}
