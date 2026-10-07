//! The gates themselves.
//!
//! Each one answers a yes/no question with a **number** attached. That is the
//! whole contract (SPEC C4): a gate that returns "this looks a bit off" cannot
//! be unit-tested, cannot gate a build, and cannot be argued with. Every
//! finding here reports what was measured and what the limit was, so a
//! disagreement about the result is a disagreement about a value.

use crate::profile::{CaptionBox, Profile, caption_box, captions_of};
use film_ir::{Film, Frame, Severity, TrackKind};
use film_media::{self, detect::Span};
use serde_json::json;

/// One measurable problem.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Finding {
    /// Gate name: `cut_pop`, `black_frame`, `caption_safe`, ...
    pub gate: String,
    pub severity: Severity,
    /// Timeline frame, when the finding is locatable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<Frame>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timecode: Option<String>,
    /// What was measured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub measured: Option<f64>,
    /// The limit it was measured against.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<f64>,
    pub message: String,
    /// What to do about it.
    pub fix: String,
}

impl Finding {
    pub fn new(
        gate: &str,
        severity: Severity,
        message: impl Into<String>,
        fix: impl Into<String>,
    ) -> Self {
        Self {
            gate: gate.into(),
            severity,
            at: None,
            timecode: None,
            measured: None,
            limit: None,
            message: message.into(),
            fix: fix.into(),
        }
    }

    pub fn at(mut self, frame: Frame, fps: film_ir::Fps) -> Self {
        self.timecode = Some(frame.timecode(fps));
        self.at = Some(frame);
        self
    }

    pub fn with(mut self, measured: f64, limit: f64) -> Self {
        self.measured = Some(measured);
        self.limit = Some(limit);
        self
    }

    pub fn to_json(&self) -> serde_json::Value {
        json!({
            "gate": self.gate,
            "severity": self.severity,
            "at": self.at.map(|f| f.0),
            "timecode": self.timecode,
            "measured": self.measured,
            "limit": self.limit,
            "message": self.message,
            "fix": self.fix,
        })
    }
}

/// Which gates to run, and how strict.
#[derive(Debug, Clone)]
pub struct GateOptions {
    pub profile: Profile,
    /// **The timeline frame the gated file's first frame carries.**
    ///
    /// `film-lang gate --output <file>` accepts any file, including a window
    /// someone rendered with `film-lang look draft` or
    /// `film_exec::render_to_file`. A windowed file's second is not the
    /// programme's second, so without this every frame a gate reports is
    /// shifted by the window's start — to a number that still formats as legal
    /// timecode and still exits 0. The defect is not a crash; it is a confident
    /// wrong answer, which is the failure class this crate exists to prevent.
    ///
    /// `Frame(0)` means the file is the whole programme, and is what a delivery
    /// render of `final.mp4` is. Anything else is the window's first timeline
    /// frame.
    ///
    /// `film-lang look draft` already reports the number it used as
    /// `frame_origin`, and used to tell the agent in prose to add it to every
    /// timecode by hand. The arithmetic belongs here: a gate that needs the
    /// reader to re-add a number before it means anything is a gate reporting
    /// in the reader's units rather than the programme's.
    pub frame_origin: Frame,
    /// A cut whose worst sample-to-sample jump exceeds this fraction of the
    /// local peak is reported as a warning.
    pub pop_warn: f64,
    /// ...and above this, as an error.
    pub pop_error: f64,
    /// Seconds of black that count as a fault.
    pub black_min_secs: f64,
    /// Seconds of frozen picture that count as a fault.
    pub freeze_min_secs: f64,
    /// Loudness deviation, in LU, that counts as a warning.
    pub loudness_tolerance_lu: f64,
    /// Treat a marginal caption as an error rather than a warning.
    pub strict_captions: bool,
    pub run: Vec<String>,
}

impl Default for GateOptions {
    fn default() -> Self {
        Self {
            profile: Profile::default(),
            frame_origin: Frame(0),
            pop_warn: 0.35,
            pop_error: 0.60,
            black_min_secs: 0.10,
            freeze_min_secs: 1.00,
            loudness_tolerance_lu: 1.0,
            strict_captions: false,
            run: all_gates(),
        }
    }
}

pub fn all_gates() -> Vec<String> {
    [
        "cut_pop",
        "black_frame",
        "freeze_frame",
        "caption_safe",
        "av_drift",
        "loudness",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

impl GateOptions {
    pub fn runs(&self, gate: &str) -> bool {
        self.run.iter().any(|g| g.eq_ignore_ascii_case(gate))
    }

    /// The thresholds and the window a run is actually held to.
    ///
    /// A report that says only "a gate failed" is not reproducible: the numbers
    /// depend on what was in force. This is what a gate config file is merged
    /// into, so the report can name it.
    pub fn limits(&self) -> GateLimits {
        GateLimits {
            profile: self.profile.name.to_string(),
            frame_origin: self.frame_origin,
            pop_warn: self.pop_warn,
            pop_error: self.pop_error,
            black_min_secs: self.black_min_secs,
            freeze_min_secs: self.freeze_min_secs,
            loudness_tolerance_lu: self.loudness_tolerance_lu,
            strict_captions: self.strict_captions,
            run: self.run.clone(),
        }
    }
}

/// What a gate run was actually held to. Serialised into the report so a
/// verdict can be replayed: without it, "no freeze fault" and "the freeze gate
/// was asked for two seconds" are the same sentence.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct GateLimits {
    pub profile: String,
    /// The timeline frame the gated file's first frame carries.
    pub frame_origin: Frame,
    pub pop_warn: f64,
    pub pop_error: f64,
    pub black_min_secs: f64,
    pub freeze_min_secs: f64,
    pub loudness_tolerance_lu: f64,
    pub strict_captions: bool,
    pub run: Vec<String>,
}

// ---------------------------------------------------------------- cut pops

/// How sharp the largest waveform step is, relative to the local peak.
///
/// A splice between two different takes almost always changes the average
/// level, which is *not* a pop. A pop is a near-full-scale step between two
/// adjacent samples. So the ratio — worst jump divided by peak amplitude —
/// separates the two cases, where a plain loudness comparison would not.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PopMeasure {
    pub ratio: f64,
    /// Seconds from the start of the analysed window to the worst jump.
    pub offset: f64,
    pub peak: f64,
}

pub fn analyse_pcm(samples: &[i16]) -> Option<PopMeasure> {
    if samples.len() < 2 {
        return None;
    }
    let mut peak = 0i32;
    let mut worst = 0i32;
    let mut worst_at = 0usize;
    for (i, s) in samples.iter().enumerate() {
        let a = *s as i32;
        if a.abs() > peak {
            peak = a.abs();
        }
        if i > 0 {
            let d = (a - samples[i - 1] as i32).abs();
            if d > worst {
                worst = d;
                worst_at = i;
            }
        }
    }
    if peak == 0 {
        return None; // digital silence: no jump is possible
    }
    Some(PopMeasure {
        ratio: worst as f64 / peak as f64,
        offset: worst_at as f64 / 48_000.0,
        peak: peak as f64 / 32768.0,
    })
}

/// Read a short mono window of PCM as signed 16-bit samples.
pub fn read_pcm(
    file: &std::path::Path,
    start: f64,
    dur: f64,
) -> Result<Vec<i16>, film_media::MediaError> {
    let args = vec![
        "-hide_banner".to_string(),
        "-nostats".to_string(),
        "-ss".to_string(),
        format!("{start:.6}"),
        "-i".to_string(),
        file.display().to_string(),
        "-t".to_string(),
        format!("{dur:.6}"),
        "-vn".to_string(),
        "-ac".to_string(),
        "1".to_string(),
        "-ar".to_string(),
        "48000".to_string(),
        "-f".to_string(),
        "s16le".to_string(),
        "-".to_string(),
    ];
    let bytes = film_media::exec::run_bytes("ffmpeg", &args)?;
    Ok(bytes
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]))
        .collect())
}

/// Half-width of the window analysed around a cut, in seconds.
const POP_WINDOW: f64 = 0.02;

pub fn cut_pop_gate(film: &Film, output: &std::path::Path, opts: &GateOptions) -> Vec<Finding> {
    let mut out = Vec::new();
    let fps = film.meta.fps;
    let origin = opts.frame_origin;
    let cuts = film_media::cut_points(film);
    if cuts.is_empty() {
        return out;
    }

    for cut in cuts {
        // `cut` is a timeline frame; the file under the gate starts at
        // `origin`. A cut before the window's first frame is not in the file at
        // all, so the boundary is inclusive at the start: a cut on the window's
        // first frame is inside, a cut exactly one frame before it is not.
        if cut < origin {
            continue;
        }
        // The file is indexed from its own zero, so the seek is window-relative
        // and the reported frame is the timeline one. Mixing the two — seeking
        // with the timeline frame while reporting the timeline frame — is what
        // made a windowed gate read the wrong 40ms and then name the right
        // cut.
        //
        // There is no upper edge to test: a gated window is a contiguous range
        // of this film, so every cut the IR knows is either inside it or not
        // rendered, and a cut past the rendered end has no audio to measure
        // (`analyse_pcm` reads silence as no jump at all).
        let t = fps.frames_to_seconds(cut.0 - origin.0);
        let start = (t - POP_WINDOW).max(0.0);
        let samples = match read_pcm(output, start, POP_WINDOW * 2.0) {
            Ok(s) => s,
            Err(e) => {
                out.push(
                    Finding::new(
                        "cut_pop",
                        Severity::Warning,
                        format!("could not read audio at the cut: {e}"),
                        "Check the render actually contains an audio stream.",
                    )
                    // Named, because "a cut was examined and could not be
                    // read" and "no cut was examined" have to be tellable apart:
                    // one is a render fault, the other is a window that did not
                    // contain this cut at all.
                    .at(cut, fps),
                );
                continue;
            }
        };
        let Some(m) = analyse_pcm(&samples) else {
            continue;
        };

        if m.ratio >= opts.pop_warn {
            let sev = if m.ratio >= opts.pop_error {
                Severity::Error
            } else {
                Severity::Warning
            };
            out.push(
                Finding::new(
                    "cut_pop",
                    sev,
                    format!(
                        "waveform jumps {:.0}% of peak amplitude at the cut ({:.1}ms window \
                         at the boundary)",
                        m.ratio * 100.0,
                        m.offset * 1000.0
                    ),
                    "Add a short audio crossfade or a few milliseconds of fade at this cut: \
                     `film-lang clip filter <clip-id> --op audio_fade_out --value 0.02`.",
                )
                .at(cut, fps)
                .with(m.ratio, opts.pop_warn),
            );
        }
    }
    out
}

// ---------------------------------------------------------------- picture

/// Report a detector's spans as programme positions.
///
/// **`Span::start` is seconds into the file, not into the programme.** The file
/// being gated may be a window, so the frame and the "into the programme"
/// number are both rebased by `origin`; reading them as-is produces a
/// timecode that is formatted correctly and points at the wrong shot.
fn span_findings(
    gate: &str,
    spans: &[Span],
    film: &Film,
    origin: Frame,
    limit_secs: f64,
    what: &str,
    fix: &str,
) -> Vec<Finding> {
    let fps = film.meta.fps;
    spans
        .iter()
        .filter(|s| s.duration() >= limit_secs)
        .map(|s| {
            let timeline = Frame(origin.0 + fps.seconds_to_frames(s.start));
            Finding::new(
                gate,
                Severity::Error,
                format!(
                    "{what} for {:.2}s starting at {:.2}s into the programme",
                    s.duration(),
                    fps.frames_to_seconds(timeline.0)
                ),
                fix.to_string(),
            )
            .at(timeline, fps)
            .with(s.duration(), limit_secs)
        })
        .collect()
}

pub fn black_gate(
    film: &Film,
    output: &std::path::Path,
    opts: &GateOptions,
) -> Result<Vec<Finding>, film_media::MediaError> {
    let spans = film_media::detect_black(output, opts.black_min_secs)?;
    Ok(span_findings(
        "black_frame",
        &spans,
        film,
        opts.frame_origin,
        opts.black_min_secs,
        "picture reached absolute zero",
        "The chain stopped delivering picture, which is a fault rather than a look: \
         a wrong or unreadable source, a decode failure, or a scale/format mismatch. \
         If you meant a very dark frame, give it real values — RGB(2,2,4) measures \
         about 0.9% full range and passes. film-lang will not lift blacks for you.",
    ))
}

pub fn freeze_gate(
    film: &Film,
    output: &std::path::Path,
    opts: &GateOptions,
) -> Result<Vec<Finding>, film_media::MediaError> {
    let spans = film_media::detect_freeze(output, opts.freeze_min_secs, -60.0)?;
    Ok(span_findings(
        "freeze_frame",
        &spans,
        film,
        opts.frame_origin,
        opts.freeze_min_secs,
        "picture is frozen",
        "A still frame this long reads as a rendering fault. Check for a source clip whose \
         out-point sits past the end of the media.",
    ))
}

// ---------------------------------------------------------------- captions

/// How far outside the safe area a caption box sits, in pixels. Positive means
/// it is outside on that edge.
pub fn safe_area_breach(box_: &CaptionBox, profile: &Profile, w: u32, h: u32) -> f64 {
    let (wf, hf) = (w as f64, h as f64);
    let s = profile.safe;
    let top_limit = hf * s.top;
    let bottom_limit = hf * (1.0 - s.bottom);
    let left_limit = wf * s.left;
    let right_limit = wf * (1.0 - s.right);

    let breaches = [
        top_limit - box_.top,       // box too high
        box_.bottom - bottom_limit, // box too low
        left_limit - box_.left,
        box_.right - right_limit,
    ];
    breaches.into_iter().fold(0.0f64, f64::max)
}

pub fn caption_gate(film: &Film, opts: &GateOptions) -> Vec<Finding> {
    let mut out = Vec::new();
    let fps = film.meta.fps;
    let (w, h) = (film.output.width, film.output.height);

    for (at, dur, body, style) in captions_of(film) {
        // A cue's frames are already timeline frames — the gate reads them from
        // the IR, not from the file — so nothing here is rebased. What still
        // has to be asked is whether the cue is *in the rendered file at all*:
        // gating a window must not report a caption that window never
        // delivered, or an agent is sent to fix pixels nobody rendered. A cue
        // ending exactly on the window's first frame is outside it.
        if at.0 + dur.0 <= opts.frame_origin.0 {
            continue;
        }
        let b = caption_box(&body, &style, w, h);
        let breach = safe_area_breach(&b, &opts.profile, w, h);
        if breach <= 0.0 {
            continue;
        }
        // Marginal (within one line height) is a warning unless --strict.
        let line_h = b.font_size * 1.2;
        let sev = if breach > line_h || opts.strict_captions {
            Severity::Error
        } else {
            Severity::Warning
        };
        out.push(
            Finding::new(
                "caption_safe",
                sev,
                format!(
                    "caption sits {:.0}px outside the `{}` safe area (box {:.0}..{:.0} of {}, \
                     {} line(s) at {:.0}px)",
                    breach, opts.profile.name, b.top, b.bottom, h, b.lines, b.font_size
                ),
                format!(
                    "Shorten the caption, lower the font size, or switch to profile `master`. \
                     For `{}` the safe area is top {:.0}% / bottom {:.0}%.",
                    opts.profile.name,
                    opts.profile.safe.top * 100.0,
                    opts.profile.safe.bottom * 100.0
                ),
            )
            .at(at, fps)
            .with(breach, 0.0),
        );
    }
    out
}

// ---------------------------------------------------------------- audio

/// Loudness, against two different targets, as two findings.
///
/// The two questions are not the same question and collapse to one only if you
/// accept an answer nobody can act on:
///
/// * **Did the render hit the document?** `film.audio.integrated_lufs` is what
///   the film says it wants. The render is measured against it, and a miss is a
///   render fault: the document asked for a level and the pixels do not have it.
/// * **Does the document suit the platform?** [`Profile::target_lufs`] is what
///   the delivery target expects. The same measurement is compared against it
///   too, and a disagreement is a *choice* — it is not a fault, so it is a
///   warning.
///
/// They come apart in practice: `film-lang audio set --lufs -23` satisfies the
/// first and, on a social profile, is exactly what trips the second. Reported
/// as one finding, the reader has to guess which one they are looking at.
///
/// **Origin-independent by construction.** `measure_loudness` reads the whole
/// file, and a window is not a programme: rebasing a window's loudness would
/// mean inventing the loudness of the part nobody rendered. `frame_origin`
/// therefore does not enter this gate, and the comment is here so the next
/// reader does not go looking for a rebasing that is deliberately absent.
pub fn loudness_gate(
    film: &Film,
    output: &std::path::Path,
    opts: &GateOptions,
) -> Result<Vec<Finding>, film_media::MediaError> {
    let Some(measured) = film_media::measure_loudness(output)? else {
        return Ok(vec![Finding::new(
            "loudness",
            Severity::Warning,
            "could not measure loudness (no audio, or the file is silent)",
            "If this cut is meant to have sound, the render produced an unusable audio stream.",
        )]);
    };

    let mut out = Vec::new();

    let document_target = film.audio.integrated_lufs;
    let miss = (measured - document_target).abs();
    if miss > opts.loudness_tolerance_lu {
        out.push(
            Finding::new(
                "loudness",
                if miss > 3.0 {
                    Severity::Error
                } else {
                    Severity::Warning
                },
                format!(
                    "integrated loudness is {measured:.1} LUFS against the document's \
                     {document_target:.1} LUFS target ({miss:.1} LU away), so the render \
                     did not hit what the film asks for",
                    measured = measured,
                    document_target = document_target,
                    miss = miss
                ),
                format!(
                    "State the target the render should have reached with \
                     `film-lang audio set --lufs {document_target:.1}`, then re-run; or \
                     accept this measurement by raising `loudness_tolerance_lu` in a gate \
                     config passed as `--gate-config <path>`.",
                    document_target = document_target
                ),
            )
            .with(measured, document_target),
        );
    }

    let platform_target = opts.profile.target_lufs;
    // Skipped when the platform asks for what the document already asks for.
    // Then the two findings would be one measurement restated with a
    // different severity — an agent reading "loudness: Error" and
    // "loudness_platform: Warning" about the same 13 LU miss has been told
    // something contradictory, not something precise. There is no second
    // question to answer.
    if (platform_target - document_target).abs() > opts.loudness_tolerance_lu {
        let disagree = (measured - platform_target).abs();
        if disagree > opts.loudness_tolerance_lu {
            out.push(
                Finding::new(
                    "loudness_platform",
                    Severity::Warning,
                    format!(
                        "integrated loudness is {measured:.1} LUFS, but profile `{}` expects \
                         {platform_target:.1} LUFS ({disagree:.1} LU away): the render is fine, \
                         the document is aimed at a different platform",
                        opts.profile.name,
                        measured = measured,
                        platform_target = platform_target,
                        disagree = disagree
                    ),
                    format!(
                        "`film-lang audio set --lufs {platform_target:.1}` moves the document \
                         onto `{name}`, or pass `--profile` for a target you did intend; \
                         `film-lang audio show` prints what the document currently asks for.",
                        platform_target = platform_target,
                        name = opts.profile.name
                    ),
                )
                .with(measured, platform_target),
            );
        }
    }

    Ok(out)
}

/// Audio/video drift between the two delivered streams.
///
/// **Origin-independent**, like `loudness_gate`: it compares the durations of
/// the file's own two streams, so there is no position to rebase and
/// `frame_origin` does not appear here.
pub fn av_drift_gate(
    film: &Film,
    output: &std::path::Path,
) -> Result<Vec<Finding>, film_media::MediaError> {
    let durations = film_media::stream_durations(output)?;
    let v = durations
        .iter()
        .find(|(k, _)| k == "video")
        .map(|(_, d)| *d);
    let a = durations
        .iter()
        .find(|(k, _)| k == "audio")
        .map(|(_, d)| *d);
    let (Some(v), Some(a)) = (v, a) else {
        return Ok(Vec::new()); // a single-stream output has nothing to drift from
    };
    let fps = film.output.fps;
    let drift_frames = ((v - a).abs() * fps.as_f64()).round();
    if drift_frames < 1.0 {
        return Ok(Vec::new());
    }
    Ok(vec![
        Finding::new(
            "av_drift",
            if drift_frames > 3.0 {
                Severity::Error
            } else {
                Severity::Warning
            },
            format!(
                "audio and video differ by {drift_frames:.0} frame(s) \
                 (video {v:.3}s, audio {a:.3}s)"
            ),
            "Usually a clip whose out-point sits past the end of its media, so ffmpeg pads \
             silence. Check src_out against the asset duration.",
        )
        .with(drift_frames, 1.0),
    ])
}

/// Re-export for gates that need to reason about tracks.
pub fn is_active_video_track(film: &Film, track_id: &str) -> bool {
    film.track(track_id)
        .map(|t| t.kind == TrackKind::Video && !t.muted)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(v: &[i16]) -> Vec<i16> {
        v.to_vec()
    }

    #[test]
    fn a_clean_join_has_no_jump() {
        // A fade: no single step is large relative to the peak.
        let mut v: Vec<i16> = (0..4800)
            .map(|i| ((i as f32 / 400.0).sin() * 8000.0) as i16)
            .collect();
        v.truncate(4800);
        let m = analyse_pcm(&samples(&v)).unwrap();
        assert!(m.ratio < 0.2, "a sine should not look like a pop: {m:?}");
    }

    #[test]
    fn a_hard_splice_is_detected() {
        // Two unrelated signals meeting at full scale: the classic pop.
        let mut v: Vec<i16> = (0..2400)
            .map(|i| ((i as f32 / 37.0).sin() * 30000.0) as i16)
            .collect();
        v.extend((0..2400).map(|i| ((i as f32 / 41.0).sin() * 30000.0) as i16));
        let m = analyse_pcm(&v).unwrap();
        assert!(m.ratio > 0.5, "a splice should read as a pop: {m:?}");
    }

    #[test]
    fn digital_silence_reports_nothing() {
        assert!(analyse_pcm(&vec![0i16; 1000]).is_none());
    }

    #[test]
    fn a_single_sample_is_not_analysable() {
        assert!(analyse_pcm(&[1]).is_none());
        assert!(analyse_pcm(&[]).is_none());
    }

    #[test]
    fn a_quiet_passage_does_not_manufacture_a_pop() {
        // Same shape as the splice case but at low level: the peak scales too,
        // so the ratio stays put. This is why the measure is a *ratio*.
        let v: Vec<i16> = (0..2000)
            .map(|i| ((i as f32 / 37.0).sin() * 300.0) as i16)
            .collect();
        let m = analyse_pcm(&v).unwrap();
        assert!(m.ratio < 0.9);
        assert!(m.peak < 0.05, "this passage really is near-silent: {m:?}");
    }

    #[test]
    fn safe_area_breach_is_zero_for_a_box_inside() {
        let b = CaptionBox {
            top: 700.0,
            bottom: 780.0,
            left: 500.0,
            right: 1420.0,
            lines: 1,
            font_size: 64.0,
        };
        let p = Profile::default();
        assert_eq!(safe_area_breach(&b, &p, 1920, 1080), 0.0);
    }

    #[test]
    fn safe_area_breach_is_positive_for_a_box_overhanging() {
        let p = *profile_by_name_for_test("tiktok");
        let b = CaptionBox {
            top: 100.0,
            bottom: 200.0,
            left: 0.0,
            right: 1080.0,
            lines: 1,
            font_size: 64.0,
        };
        assert!(safe_area_breach(&b, &p, 1080, 1920) > 0.0);
    }

    fn profile_by_name_for_test(n: &str) -> &'static Profile {
        crate::profile::profile_by_name(n).unwrap()
    }
}
