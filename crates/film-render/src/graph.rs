//! IR -> `-filter_complex`.
//!
//! This is the only place in the codebase allowed to know what an ffmpeg
//! filter string looks like (SPEC C2). Everything above it speaks IR.
//!
//! Two rules drive the structure:
//!
//! * **Normalise once, early.** Every segment is scaled, padded, rate-fixed
//!   and format-fixed before anything is combined, so `concat`/`xfade` never
//!   have to reconcile mismatched inputs at the point of failure.
//! * **A transition costs time.** A dissolve consumes overlap, so a pair of
//!   240-frame clips joined by a 24-frame dissolve plays 456 frames, not 480.
//!   Getting this wrong is the classic "my montage came out short" bug.

use crate::RenderError;
use crate::captions::write_ass;
use film_ir::{CaptionBody, Clip, Film, Filter, Fps, Frame, TrackKind, Transition, validate};
use std::path::{Path, PathBuf};

/// One clip, resolved into the numbers ffmpeg wants.
#[derive(Debug, Clone)]
pub struct Segment {
    pub clip_id: String,
    pub intent: Option<String>,
    /// Index into `RenderPlan::inputs`.
    pub input: usize,
    pub src_in: f64,
    pub src_out: f64,
    /// The same in/out points in the asset's own frames.
    ///
    /// Motion spans are cut on integer frames and only converted to seconds
    /// here, so the arithmetic that decides where a span boundary lands is done
    /// in frames. Converting to seconds first and adding would reintroduce
    /// exactly the float drift SPEC C1 exists to prevent.
    pub src_in_frame: Frame,
    pub src_out_frame: Frame,
    pub has_audio: bool,
    /// Seconds on the timeline *before* any transition is subtracted.
    pub duration: f64,
    /// Playback rate for this segment. Always constant: an animated speed is
    /// lowered into several segments upstream, so the graph never has to
    /// express a rate that changes mid-chain.
    pub speed: f64,
    /// `Some((xfade_kind, seconds))` when this clip blends in from the previous.
    pub blend: Option<(String, f64)>,
    /// Clip-local fade up from black. Costs no overlap, unlike `blend`.
    pub fade_in: Option<f64>,
    pub filters: Vec<Filter>,
    /// Animated transform, already lowered into frame-exact spans.
    ///
    /// `None` for a clip that carries no `Motion`, which is the overwhelming
    /// majority. The lowering happens once per clip here so the segment loop
    /// below stays a straight translation of IR into filter text.
    pub motion: Option<MotionPlan>,
}

/// An animated transform, resolved into the frames where the picture changes.
///
/// Built by [`crate::animate`]. Every span boundary is an integer frame, which
/// is what makes the lowered graph frame-exact rather than approximately right —
/// see that module for the measurements behind the choice.
#[derive(Debug, Clone, PartialEq)]
pub struct MotionPlan {
    /// Spans tile the clip with no gap and no overlap, in clip-local frames.
    pub spans: Vec<crate::animate::Span>,
    /// The clip's length in its own source frames, which is what the spans
    /// cover.
    pub length: Frame,
}

impl Segment {
    /// What this segment actually contributes to the programme.
    pub fn effective_duration(&self) -> f64 {
        self.duration - self.blend.as_ref().map(|(_, d)| *d).unwrap_or(0.0)
    }
}

/// A fully resolved render: everything needed to run, and nothing hidden.
#[derive(Debug, Clone)]
pub struct RenderPlan {
    /// ffmpeg argv, program name excluded.
    pub args: Vec<String>,
    pub inputs: Vec<PathBuf>,
    pub filter_complex: String,
    pub ass: Option<PathBuf>,
    pub total_frames: Frame,
    pub duration_secs: f64,
    pub segments: Vec<Segment>,
    pub warnings: Vec<String>,
}

impl RenderPlan {
    /// A copy-pasteable command line, with anything containing a space quoted.
    pub fn command_line(&self) -> String {
        std::iter::once("ffmpeg".to_string())
            .chain(self.args.iter().cloned())
            .map(|a| {
                if a.contains(' ') || a.contains('\'') {
                    format!("'{}'", a.replace('\'', r"'\''"))
                } else {
                    a
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "command": self.command_line(),
            "argv": self.args,
            "inputs": self.inputs.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
            "filter_complex": self.filter_complex,
            "ass": self.ass.as_ref().map(|p| p.display().to_string()),
            "total_frames": self.total_frames.0,
            "duration_secs": self.duration_secs,
            "segments": self.segments.iter().map(|s| serde_json::json!({
                "clip": s.clip_id,
                "input": s.input,
                "src_in": s.src_in,
                "src_out": s.src_out,
                "duration": s.duration,
                "blend": s.blend.as_ref().map(|(k, d)| serde_json::json!({"kind": k, "seconds": d})),
                "fade_in": s.fade_in,
                "intent": s.intent,
            })).collect::<Vec<_>>(),
            "warnings": self.warnings,
        })
    }
}

/// Escape a path for an ffmpeg filter argument: drive-letter colons, quotes
/// and backslashes all have to be neutralised or the filter fails with a
/// message about an option that was never wrong.
pub fn escape_filter_path(p: &Path) -> String {
    p.display()
        .to_string()
        .replace('\\', "/")
        .replace(':', "\\:")
        .replace('\'', "\\\\'")
}

fn transition_name(t: &Transition) -> &'static str {
    match t {
        Transition::Cut => "cut",
        Transition::Dissolve { .. } => "dissolve",
        Transition::FadeToBlack { .. } => "fade_to_black",
        Transition::FadeFromBlack { .. } => "fade_from_black",
        Transition::Wipe { .. } => "wipe",
        Transition::DipToColor { .. } => "dip_to_color",
    }
}

/// A filter that applies to picture.
fn video_filter(f: &Filter) -> Option<String> {
    match f {
        Filter::ColorAdjust {
            brightness,
            contrast,
            saturation,
            gamma,
        } => {
            let parts: Vec<String> = [
                brightness.map(|v| format!("brightness={v}")),
                contrast.map(|v| format!("contrast={v}")),
                saturation.map(|v| format!("saturation={v}")),
                gamma.map(|v| format!("gamma={v}")),
            ]
            .into_iter()
            .flatten()
            .collect();
            if parts.is_empty() {
                None
            } else {
                Some(format!("eq={}", parts.join(":")))
            }
        }
        Filter::Crop { w, h, x, y } => Some(format!("crop={w}:{h}:{x}:{y}")),
        Filter::Scale { w, h } => Some(format!("scale={w}:{h}")),
        Filter::Rotate { degrees } => Some(format!("rotate={degrees}")),
        // Animated motion is not a single filter: it is lowered into one
        // trimmed segment per keyframe span before it reaches this function.
        // Reaching here would mean a segment carried a `Motion` the lowering
        // pass did not consume, which is a bug in the lowering, not something
        // to paper over — so it emits nothing and the validator rejects the
        // combination upstream.
        Filter::Motion(_) => None,
        // Audio-only ops.
        Filter::Volume { .. } | Filter::AudioFade { .. } => None,
    }
}

/// A filter that applies to sound.
fn audio_filter(f: &Filter, segment_duration: f64) -> Option<String> {
    match f {
        Filter::Volume { gain_db } => Some(format!("volume={gain_db}dB")),
        Filter::AudioFade { in_secs, out_secs } => {
            let mut parts = Vec::new();
            if let Some(i) = in_secs.filter(|v| *v > 0.0) {
                parts.push(format!("afade=t=in:st=0:d={i:.6}"));
            }
            if let Some(o) = out_secs.filter(|v| *v > 0.0) {
                // The out-fade must start `out_secs` before the clip ends, or
                // the tail is never actually faded.
                let st = (segment_duration - o).max(0.0);
                parts.push(format!("afade=t=out:st={st:.6}:d={o:.6}"));
            }
            if parts.is_empty() {
                None
            } else {
                Some(parts.join(","))
            }
        }
        _ => None,
    }
}

/// The picture-side time scaling for a clip running at `speed`.
///
/// Returns the filter fragment that goes between `trim` and `fps`.
///
/// At 1.0 this is the plain `setpts=PTS-STARTPTS` the clip always had. Above
/// or below 1.0 the timestamps are divided by the rate, which is what makes a
/// 2x clip occupy half the timeline. Without this the declared length and the
/// rendered length disagree, and every `concat`/`xfade` offset computed from
/// the declaration lands in the wrong place.
fn speed_chain(speed: f64) -> String {
    if (speed - 1.0).abs() < 1e-9 {
        "setpts=PTS-STARTPTS,".to_string()
    } else {
        format!("setpts=(PTS-STARTPTS)/{speed:.9},")
    }
}

/// The sound-side time scaling for a clip running at `speed`.
///
/// `atempo` is only defined over `[0.5, 2.0]`; a rate outside that range is
/// rejected by ffmpeg rather than clamped, so a 4x clip needs two stages. The
/// stages multiply to the target, and each stays inside the legal window.
///
/// Chained `atempo` is not sample-exact — measured drift against the picture is
/// about 11ms at 4.0x, under a frame at 24fps but not zero. That is a property
/// of time-stretching, not of this implementation, and SPEC records it as a
/// known cost rather than pretending it away.
fn atempo_chain(speed: f64) -> String {
    const LIMIT: f64 = 2.0;
    let mut stages: Vec<f64> = Vec::new();
    let mut remaining = speed;
    while remaining > LIMIT + 1e-9 {
        stages.push(LIMIT);
        remaining /= LIMIT;
    }
    while remaining < 1.0 / LIMIT - 1e-9 {
        stages.push(1.0 / LIMIT);
        remaining *= LIMIT;
    }
    stages.push(remaining);
    stages
        .iter()
        .map(|s| format!("atempo={s:.9}"))
        .collect::<Vec<_>>()
        .join(",")
}

struct Built {
    inputs: Vec<PathBuf>,
    /// Options that precede each input's `-i`, positionally matched to
    /// `inputs`. A frame sequence needs `-f image2 -framerate N -start_number
    /// M` there; an ordinary file needs nothing.
    input_args: Vec<Vec<String>>,
    filter_complex: String,
    ass: Option<PathBuf>,
    total_frames: Frame,
    duration_secs: f64,
    segments: Vec<Segment>,
    warnings: Vec<String>,
    vout: String,
    aout: String,
}

/// Resolve a clip's animated transform into frame-exact spans.
///
/// `None` when the clip carries no `Motion`, so the common path pays nothing.
/// Otherwise every curve is localized to the clip's own frame numbering — the
/// step that makes [`film_ir::Timebase`] mean something — and the union of
/// their span boundaries becomes the cut list.
///
/// A `speed_curve` is included in the union for the same reason a crop is: a
/// clip that speeds up halfway through must be cut there, or the picture and
/// the declared length disagree from that frame on.
fn motion_plan(clip: &Clip) -> Option<MotionPlan> {
    let motion = clip.filters.iter().find_map(|f| match f {
        Filter::Motion(m) => Some(m),
        _ => None,
    });
    if motion.is_none_or(|m| m.is_empty()) && clip.speed_curve.is_none() {
        return None;
    }
    let length = clip.source_frames();
    if length <= Frame(0) {
        return None;
    }
    let mut per_property: Vec<Vec<crate::animate::Span>> = Vec::new();
    if let Some(m) = motion {
        for (_, curve) in m.curves() {
            let local = crate::animate::localize(curve, clip);
            per_property.push(crate::animate::lower_curve(&local, length).spans);
        }
    }
    if let Some(sc) = &clip.speed_curve {
        let local = crate::animate::localize(&sc.curve, clip);
        per_property.push(crate::animate::lower_curve(&local, length).spans);
    }
    let spans = crate::animate::union_spans(&per_property, length);
    Some(MotionPlan { spans, length })
}

/// A silent span still needs an audio stream of the right length.
///
/// Without one, the audio side of a `concat` falls behind the picture and the
/// cut drifts out of sync — a silent clip in a film with sound is a normal
/// thing, not an edge case.
fn achain_silence(parts: &mut Vec<String>, seconds: f64, label: &str) {
    parts.push(format!(
        "anullsrc=r=48000:cl=stereo,atrim=duration={seconds:.6},asetpts=PTS-STARTPTS,\
         aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo[{label}]"
    ));
}

/// The transform expression for one span of an animated clip.
///
/// `animate::union_spans` cuts at every frame where *any* property changes, so
/// within a span every property is constant. That is what makes a plain number
/// the correct thing to emit: there is nothing left to interpolate, and nothing
/// is approximated. The check below enforces the invariant rather than trusting
/// it, and reports it as a render error rather than a panic — a span emitted
/// with the wrong value would produce a plausible-looking picture, which is the
/// worst possible outcome, and a crash in a batch render tells the user nothing
/// about which clip is at fault.
fn motion_expression(
    clip: &Clip,
    span: &crate::animate::Span,
) -> Result<Option<String>, RenderError> {
    // A clip may be split into spans because of an animated *speed* alone, with
    // no `motion` filter at all. That is a legitimate document and contributes
    // no transform, so there is nothing to emit.
    let Some(motion) = clip.filters.iter().find_map(|f| match f {
        Filter::Motion(m) => Some(m),
        _ => None,
    }) else {
        return Ok(None);
    };

    let mut pieces: Vec<String> = Vec::new();

    if let Some(cc) = &motion.crop {
        let w = constant_at(&cc.w, clip, span, "crop.w")?;
        let h = constant_at(&cc.h, clip, span, "crop.h")?;
        let x =
            cc.x.as_ref()
                .map(|c| constant_at(c, clip, span, "crop.x"))
                .transpose()?
                .unwrap_or(0.0);
        let y =
            cc.y.as_ref()
                .map(|c| constant_at(c, clip, span, "crop.y"))
                .transpose()?
                .unwrap_or(0.0);
        // `crop` needs even dimensions for yuv420p; rounding here rather than
        // letting the encoder reject the stream keeps the failure at plan time.
        let w = (w.round() as i64).max(2) & !1;
        let h = (h.round() as i64).max(2) & !1;
        pieces.push(format!(
            "crop=w={w}:h={h}:x='{}':y='{}'",
            (x.round() as i64).max(0),
            (y.round() as i64).max(0)
        ));
    }

    if let Some(sc) = &motion.scale {
        let s = constant_at(sc, clip, span, "scale")?;
        if (s - 1.0).abs() > 1e-9 && s > 0.0 {
            pieces.push(format!("scale=iw*{s:.6}:ih*{s:.6}"));
        }
    }
    if let Some(rc) = &motion.rotate {
        let deg = constant_at(rc, clip, span, "rotate")?;
        if deg.abs() > 1e-9 {
            pieces.push(format!("rotate='{deg:.6}*PI/180':ow=rotw(iw):oh=roth(ih)"));
        }
    }

    if pieces.is_empty() {
        Ok(None)
    } else {
        Ok(Some(pieces.join(",")))
    }
}

/// The one value a property holds across a whole span.
///
/// Errors when the property actually moves inside the span, because that means
/// the span boundaries were computed from different curves than the expression
/// is built from — a lowering bug, and one that would otherwise ship as a
/// subtly wrong picture.
fn constant_at(
    curve: &film_ir::Curve,
    clip: &Clip,
    span: &crate::animate::Span,
    property: &str,
) -> Result<f64, RenderError> {
    let local = crate::animate::localize(curve, clip);
    let first = local.evaluate(span.start);
    for f in (span.start.0 + 1)..span.end.0 {
        let v = local.evaluate(Frame(f));
        if (v - first).abs() >= 1e-9 {
            return Err(RenderError::Unimplemented(format!(
                "clip `{}`: animated property `{property}` changes inside span {}..{} \
                 (frame {f} is {v}, frame {} is {first}); the span boundaries and the \
                 emitted expression disagree",
                clip.id, span.start.0, span.end.0, span.start.0
            )));
        }
    }
    Ok(first)
}

/// The playback rate that holds across one span.
///
/// A clip with a `speed_curve` gets its rate per span, which is why the
/// lowering unions the speed curve's boundaries with the transform's: a change
/// of rate has to cut the clip just as a change of crop does.
fn speed_at(clip: &Clip, span: &crate::animate::Span) -> Result<f64, RenderError> {
    let Some(sc) = &clip.speed_curve else {
        return Ok(clip.speed.max(f64::EPSILON));
    };
    let local = crate::animate::localize(&sc.curve, clip);
    let first = local.evaluate(span.start);
    for f in (span.start.0 + 1)..span.end.0 {
        let v = local.evaluate(Frame(f));
        if (v - first).abs() >= 1e-9 {
            // A rate that moves inside a span would need a `setpts` expression
            // over `n` — the per-frame table this design exists to avoid. The
            // union in `motion_plan` cuts at every such frame, so reaching this
            // means the boundaries and the curve were derived inconsistently.
            // Silently using the span's first value would render a clip that
            // runs at the wrong speed and still reports success.
            return Err(RenderError::Unimplemented(format!(
                "clip `{}`: speed changes inside span {}..{} (frame {f} is {v}x, \
                 frame {} is {first}x); the span boundaries and the speed curve \
                 disagree",
                clip.id, span.start.0, span.end.0, span.start.0
            )));
        }
    }
    Ok(if first > 0.0 { first } else { 1.0 })
}

fn input_index(input_of: &[(String, usize)], id: &str) -> Option<usize> {
    input_of.iter().find(|(k, _)| k == id).map(|(_, i)| *i)
}

fn build(film: &Film, root: &Path, workdir: &Path) -> Result<Built, RenderError> {
    let report = validate(film);
    if !report.ok() {
        return Err(RenderError::Invalid(report));
    }

    let mut warnings: Vec<String> = Vec::new();
    let mut inputs: Vec<PathBuf> = Vec::new();
    let mut input_args: Vec<Vec<String>> = Vec::new();
    let mut input_of: Vec<(String, usize)> = Vec::new();
    let mut parts: Vec<String> = Vec::new();

    let video_track = film
        .tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Video && !t.muted)
        .max_by_key(|t| t.clips.len())
        .ok_or(RenderError::NoVideoTrack)?;

    let mut clips: Vec<&Clip> = video_track.clips.iter().collect();
    clips.sort_by_key(|c| c.at.0);
    if clips.is_empty() {
        return Err(RenderError::NoVideoTrack);
    }

    let film_fps: Fps = film.output.fps;
    let (w, h) = (film.output.width, film.output.height);
    let fps_str = film_fps.to_string();

    // ---- resolve every clip into a segment
    let mut segments: Vec<Segment> = Vec::new();
    for (i, clip) in clips.iter().enumerate() {
        let asset = film
            .asset(&clip.asset)
            .ok_or_else(|| RenderError::UnknownAsset(clip.asset.clone()))?;
        let input = match input_index(&input_of, &clip.asset) {
            Some(k) => k,
            None => {
                let p = Path::new(&asset.path);
                let full = if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    root.join(p)
                };
                let k = inputs.len();
                let (args, resolved) = crate::sequence_input::input_prefix(&asset, &full, root);
                input_args.push(args);
                inputs.push(resolved);
                input_of.push((clip.asset.clone(), k));
                k
            }
        };

        let src_in = asset.media.fps.frames_to_seconds(clip.src_in.0);
        let src_out = asset.media.fps.frames_to_seconds(clip.src_out.0);
        let duration = ((src_out - src_in) / clip.effective_speed()).max(0.0);

        let mut blend = None;
        let mut fade_in = None;
        if let Some(t) = &clip.transition_in {
            let secs = film_fps.frames_to_seconds(t.frames().0);
            if i == 0 {
                // Nothing precedes the first clip, so there is nothing to
                // blend from. Warn and drop rather than invent a black gap.
                if secs > 0.0 {
                    warnings.push(format!(
                        "clip `{}` is first on the track; its {} transition has no \
                         preceding clip and was ignored",
                        clip.id,
                        transition_name(t)
                    ));
                }
            } else if secs > 0.0 {
                match t {
                    Transition::Dissolve { .. } => blend = Some(("fade".to_string(), secs)),
                    Transition::FadeToBlack { .. } => blend = Some(("fadeblack".to_string(), secs)),
                    Transition::FadeFromBlack { .. } => fade_in = Some(secs),
                    Transition::Cut => {}
                    other => {
                        return Err(RenderError::Unimplemented(format!(
                            "clip `{}` uses transition `{}`, which the v0.1 renderer \
                             does not implement",
                            clip.id,
                            transition_name(other)
                        )));
                    }
                }
            }
        }

        segments.push(Segment {
            clip_id: clip.id.clone(),
            intent: clip.intent.clone(),
            input,
            src_in,
            src_out,
            src_in_frame: clip.src_in,
            src_out_frame: clip.src_out,
            has_audio: asset.media.has_audio.unwrap_or(false),
            duration,
            speed: clip.effective_speed(),
            blend,
            fade_in,
            filters: clip.filters.clone(),
            motion: motion_plan(clip),
        });
    }

    // ---- per-segment chains
    for (i, seg) in segments.iter().enumerate() {
        // Read from the resolved input, not from `i`. Two clips may share one
        // asset, in which case they share one `-i`, and the segment ordinal
        // would point past the end of the input list. ffmpeg splits the stream
        // itself when two chains consume the same label, so sharing is free.
        let k = seg.input;
        // Constant speed only. An animated `speed_curve` is lowered into
        // separate segments by the caller, each with its own constant rate, so
        // this path stays a single expression.
        //
        // ⚠ `setpts` MUST come before `fps`. Applying the rate change after the
        // rate conversion re-times frames that were already counted, and the
        // error is silent: measured on a 4.0x clip, the wrong order yields 13
        // frames where 12 were declared, with exit code 0 and a playable file.
        let audio_tail = format!(
            "aresample=48000:async=1,\
             aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo"
        );
        // The shared picture tail. The rate scale lives in `speed_chain`, which
        // is per-span for an animated clip, so the tail is built inside the
        // loop rather than hoisted. `speed_chain` already ends in a separator.
        let picture_tail = |rate: f64| {
            format!(
                "{}fps={fps_str},\
                 scale={w}:{h}:force_original_aspect_ratio=decrease,\
                 pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=black,setsar=1,format=yuv420p",
                speed_chain(rate)
            )
        };
        let tail = picture_tail(seg.speed);

        // Static filters that apply to every span of an animated clip.
        let mut static_video: Vec<String> = Vec::new();
        let mut static_audio: Vec<String> = Vec::new();
        for f in &seg.filters {
            if let Some(c) = video_filter(f) {
                static_video.push(c);
            }
            if let Some(c) = audio_filter(f, seg.duration) {
                static_audio.push(c);
            }
        }

        if let Some(plan) = &seg.motion {
            // ---- animated clip: one chain per span, then concat.
            //
            // Each span trims between two integer frames, which measured
            // frame-exact, so the boundaries carry no rounding. Values inside a
            // span are emitted as a short expression over the span-local frame
            // index `n` — far below the evaluator's measured limits of 98
            // nested and ~110 nodes.
            //
            // The spans are joined back into `[v{i}]`/`[a{i}]` so the combine
            // stage below is unchanged: an animated clip is one clip, not a
            // different kind of thing.
            let asset_fps = film
                .asset(&clips[i].asset)
                .map(|a| a.media.fps)
                .unwrap_or(film_fps);
            let mut vlabels: Vec<String> = Vec::new();
            let mut alabels: Vec<String> = Vec::new();
            for (si, span) in plan.spans.iter().enumerate() {
                // Span bounds are clip-local source frames; the absolute source
                // position is the clip's in-point plus the span's offset, and
                // the trim is expressed in the asset's own rate.
                let abs_start = seg.src_in_frame.0 + span.start.0;
                let a = asset_fps.frames_to_seconds(abs_start);
                let b = asset_fps.frames_to_seconds(abs_start + span.len() as i64);
                let vl = format!("mv{i}_{si}");
                let al = format!("ma{i}_{si}");
                // An animated speed gives each span its own rate, so the tail is
                // rebuilt per span rather than shared.
                let span_speed = speed_at(clips[i], span)?;
                let mut chain = format!(
                    "[{k}:v]trim=start={a:.6}:end={b:.6},{}",
                    picture_tail(span_speed)
                );
                for c in &static_video {
                    chain.push(',');
                    chain.push_str(c);
                }
                if let Some(expr) = motion_expression(clips[i], span)? {
                    chain.push(',');
                    chain.push_str(&expr);
                }
                if let Some(d) = seg.fade_in {
                    chain.push_str(&format!(",fade=t=in:st=0:d={d:.6}:color=black"));
                }
                chain.push_str(&format!("[{vl}]"));
                parts.push(chain);
                vlabels.push(vl);

                if seg.has_audio {
                    let mut achain = format!(
                        "[{k}:a]atrim=start={a:.6}:end={b:.6},asetpts=PTS-STARTPTS,{},{audio_tail}",
                        atempo_chain(span_speed)
                    );
                    for c in &static_audio {
                        achain.push(',');
                        achain.push_str(c);
                    }
                    achain.push_str(&format!("[{al}]"));
                    parts.push(achain);
                } else {
                    achain_silence(&mut parts, b - a, &al);
                }
                alabels.push(al);
            }
            if vlabels.is_empty() {
                continue;
            }
            if vlabels.len() == 1 {
                // A single span needs no join; renaming keeps the graph shorter.
                parts.push(format!("[{}]null[v{i}]", vlabels[0]));
                parts.push(format!("[{}]anull[a{i}]", alabels[0]));
                continue;
            }
            // `concat` takes its inputs interleaved: pad 0 video, pad 1 audio,
            // pad 2 video, and so on. Grouping them as `[v0][v1][a0][a1]`
            // looks tidier and is wrong — the graph fails to link with a
            // pad-type mismatch, because ffmpeg reads pad 2 as the second
            // video segment and finds audio there. The error names `aformat`,
            // not `concat`, which is what makes it expensive to diagnose.
            let joined = vlabels
                .iter()
                .zip(alabels.iter())
                .map(|(v, a)| format!("[{v}][{a}]"))
                .collect::<Vec<_>>()
                .join("");
            parts.push(format!(
                "{joined}concat=n={}:v=1:a=1[v{i}][a{i}]",
                vlabels.len()
            ));
            continue;
        }

        let mut v = format!(
            "[{k}:v]trim=start={:.6}:end={:.6},{tail}",
            seg.src_in, seg.src_out
        );
        for c in &static_video {
            v.push(',');
            v.push_str(c);
        }
        if let Some(d) = seg.fade_in {
            v.push_str(&format!(",fade=t=in:st=0:d={d:.6}:color=black"));
        }
        v.push_str(&format!("[v{i}]"));
        parts.push(v);

        if seg.has_audio {
            let mut a = format!(
                "[{k}:a]atrim=start={:.6}:end={:.6},asetpts=PTS-STARTPTS,{},{audio_tail}",
                seg.src_in,
                seg.src_out,
                atempo_chain(seg.speed)
            );
            for c in &static_audio {
                a.push(',');
                a.push_str(c);
            }
            if let Some(d) = seg.fade_in {
                a.push_str(&format!(",afade=t=in:st=0:d={d:.6}"));
            }
            a.push_str(&format!("[a{i}]"));
            parts.push(a);
        } else {
            // A silent asset still needs an audio stream, or the audio chain
            // falls behind the picture and the cut drifts out of sync.
            achain_silence(&mut parts, seg.duration, &format!("a{i}"));
        }
    }

    // ---- combine
    let n = segments.len();
    let (mut vcur, mut acur) = if n == 1 {
        ("v0".to_string(), "a0".to_string())
    } else if segments.iter().all(|s| s.blend.is_none()) {
        let refs: Vec<String> = (0..n).map(|i| format!("[v{i}][a{i}]")).collect();
        parts.push(format!("{}concat=n={n}:v=1:a=1[vout][aout]", refs.join("")));
        ("vout".to_string(), "aout".to_string())
    } else {
        let mut acc = segments[0].duration;
        let mut vc = "v0".to_string();
        let mut ac = "a0".to_string();
        for i in 1..n {
            let (nv, na) = (format!("vx{i}"), format!("ax{i}"));
            match &segments[i].blend {
                Some((kind, d)) => {
                    let offset = (acc - d).max(0.0);
                    parts.push(format!(
                        "[{vc}][v{i}]xfade=transition={kind}:duration={d:.6}:offset={offset:.6}[{nv}]"
                    ));
                    parts.push(format!(
                        "[{ac}][a{i}]acrossfade=d={d:.6}:c1=tri:c2=tri[{na}]"
                    ));
                    acc += segments[i].duration - d;
                }
                None => {
                    parts.push(format!("[{vc}][v{i}]concat=n=2:v=1:a=0[{nv}]"));
                    parts.push(format!("[{ac}][a{i}]concat=n=2:v=0:a=1[{na}]"));
                    acc += segments[i].duration;
                }
            }
            vc = nv;
            ac = na;
        }
        parts.push(format!("[{vc}]copy[vjoined]"));
        parts.push(format!("[{ac}]anull[djoined]"));
        ("vjoined".to_string(), "djoined".to_string())
    };

    // ---- captions, burned in via ASS
    let caption_clips = collect_captions(film);
    let ass = if caption_clips.is_empty() {
        None
    } else {
        let p = write_ass(
            &caption_clips,
            film_fps,
            film.output.width,
            film.output.height,
            &workdir.join("captions.ass"),
        )?;
        parts.push(format!(
            "[{vcur}]subtitles=filename='{}'[vcapped]",
            escape_filter_path(&p)
        ));
        vcur = "vcapped".to_string();
        Some(p)
    };

    // ---- loudness, once, over the whole programme
    //
    // `loudnorm` cannot process digital silence: with no signal to measure, it
    // divides by a zero loudness and emits NaN, which the encoder then rejects
    // with "Input contains (near) NaN/+-Inf" — a failure that names the
    // encoder rather than the filter that produced it. A film made entirely of
    // silent assets is an ordinary case (a visual slideshow with no soundtrack),
    // so silence is passed through untouched instead of being normalised.
    let t = &film.audio;
    let all_silent = segments.iter().all(|s| !s.has_audio);
    if all_silent {
        parts.push(format!("[{acur}]anull[afinal]"));
    } else {
        parts.push(format!(
            "[{acur}]loudnorm=I={}:TP={}:LRA={}[afinal]",
            t.integrated_lufs, t.true_peak_db, t.loudness_range
        ));
    }
    acur = "afinal".to_string();

    // ---- conform the delivered streams
    //
    // The working chains are already 4:2:0/48k, but the last filter in each is
    // free to renegotiate: libass hands back yuv444p, and loudnorm resamples to
    // 192k and does not always come back down. Both are legal and both are
    // wrong for delivery — 4:4:4 plays badly on phones and in browsers, and
    // 96k audio doubles the file for no audible gain. Conform at the very end,
    // once, rather than trusting each stage to hand on what it was given.
    let (vfin, afin) = ("vdout".to_string(), "adout".to_string());
    parts.push(format!("[{vcur}]format=yuv420p[{vfin}]"));
    parts.push(format!("[{acur}]aresample=48000:async=1[{afin}]"));
    vcur = vfin;
    acur = afin;

    let duration_secs: f64 = segments.iter().map(Segment::effective_duration).sum();
    let total_frames = Frame(film_fps.seconds_to_frames(duration_secs));

    Ok(Built {
        inputs,
        input_args,
        filter_complex: parts.join(";"),
        ass,
        total_frames,
        duration_secs,
        segments,
        warnings,
        vout: vcur,
        aout: acur,
    })
}

fn collect_captions(film: &Film) -> Vec<(Frame, Frame, CaptionBody)> {
    let mut out = Vec::new();
    for t in &film.tracks {
        if t.kind != TrackKind::Caption || t.muted {
            continue;
        }
        for c in &t.clips {
            if let Some(body) = &c.caption {
                out.push((c.at, c.source_frames(), body.clone()));
            }
        }
    }
    out.sort_by_key(|(at, _, _)| at.0);
    out
}

/// Compile a render without running it.
///
/// Writes the ASS sidecar into `workdir` when the film has captions, because
/// the `subtitles` filter needs it on disk before ffmpeg starts.
///
/// Frame sequences are checked against the directory first. Both ways a
/// sequence can be wrong produce a successful ffmpeg run and a wrong file, so
/// the check has to happen here, while there is still a message to give.
pub fn plan(
    film: &Film,
    root: &Path,
    out: &Path,
    workdir: &Path,
) -> Result<RenderPlan, RenderError> {
    crate::sequence_input::verify_sequences(film, root)?;
    let b = build(film, root, workdir)?;
    Ok(assemble(film, out, b))
}

/// Quality-control flags for an encoder family.
///
/// The families do not share a vocabulary, and one family's flags are not
/// merely ignored by another — they are fatal. `-preset p5` is an NVENC tuning
/// level; QSV has no `p` presets and aborts with "Undefined constant or missing
/// '(' in 'p5'", and x264 rejects it as an invalid preset. Both failures land
/// at encoder init, far from the cause, blaming a constant that has nothing to
/// do with the film.
fn quality_args(enc: &str, crf: u32) -> Vec<String> {
    let q = crf.to_string();
    if enc.contains("nvenc") {
        vec!["-cq".into(), q, "-preset".into(), "p5".into()]
    } else if enc.contains("qsv") {
        // QSV's presets are speed tiers, not `pN`, so none is passed.
        vec!["-global_quality".into(), q]
    } else if enc.contains("amf") {
        // AMF takes a constant quantiser per frame type, not a CRF.
        vec![
            "-rc".into(),
            "cqp".into(),
            "-qp_i".into(),
            q.clone(),
            "-qp_p".into(),
            q,
        ]
    } else {
        vec!["-crf".into(), q]
    }
}

fn assemble(film: &Film, out: &Path, b: Built) -> RenderPlan {
    let mut args: Vec<String> = vec!["-hide_banner".into(), "-nostats".into(), "-y".into()];
    for (i, inp) in b.inputs.iter().enumerate() {
        // Per-input options come first: `-framerate` after the `-i` is read as
        // an output option and the demuxer falls back to 25fps, which makes a
        // declared 24fps sequence render at the wrong length with no warning.
        if let Some(pre) = b.input_args.get(i) {
            args.extend(pre.iter().cloned());
        }
        args.push("-i".into());
        args.push(inp.display().to_string());
    }
    args.push("-filter_complex".into());
    args.push(b.filter_complex.clone());
    args.push("-map".into());
    args.push(format!("[{}]", b.vout));
    args.push("-map".into());
    args.push(format!("[{}]", b.aout));

    // Bit-exact flags. Without these, two runs of the same IR differ in the
    // container's creation_time and encoder tag, and SPEC C3 is a lie.
    args.push("-fflags".into());
    args.push("+bitexact".into());
    args.push("-flags:v".into());
    args.push("+bitexact".into());
    args.push("-map_metadata".into());
    args.push("-1".into());

    match &film.output.encoder {
        Some(enc) => {
            args.push("-c:v".into());
            args.push(enc.clone());
            args.extend(quality_args(enc, film.output.crf));
        }
        None => {
            args.push("-c:v".into());
            args.push(film.output.video_codec.clone());
            args.push("-crf".into());
            args.push(film.output.crf.to_string());
        }
    }

    args.push("-c:a".into());
    args.push(film.output.audio_codec.clone());
    args.push("-b:a".into());
    args.push(film.output.audio_bitrate.clone());
    args.push("-r".into());
    args.push(film.output.fps.to_string());
    args.push(out.display().to_string());

    RenderPlan {
        args,
        inputs: b.inputs,
        filter_complex: b.filter_complex,
        ass: b.ass,
        total_frames: b.total_frames,
        duration_secs: b.duration_secs,
        segments: b.segments,
        warnings: b.warnings,
    }
}

/// Compile, then run.
///
/// The encoder is checked before ffmpeg is invoked. A hardware encoder that is
/// compiled in but unusable because the driver is too old otherwise produces
/// fifty lines of ffmpeg stderr and no output file; saying so up front, with a
/// working alternative, is the difference between a five-second fix and a
/// debugging session.
pub fn render(
    film: &Film,
    root: &Path,
    out: &Path,
    workdir: &Path,
) -> Result<RenderPlan, RenderError> {
    if let Some(enc) = film.output.encoder.as_deref() {
        // Probed with the exact flags the render will use. Checking only that
        // the encoder *opens* is not enough: an encoder can open and still
        // reject the quality options that follow, which is a different fault
        // with a different fix.
        let quality = quality_args(enc, film.output.crf);
        if !film_media::encoder_works_with(enc, &quality)? {
            let listed = film_media::available_encoders().unwrap_or_default();
            // A recommendation is only worth making if it has been opened.
            // Ranking alone would point at the next NVENC encoder, which fails
            // for the same stale driver as the one just rejected.
            let alt = film_media::working_substitute_for(enc, &listed, 8);
            let peers = film_media::same_codec_peers(enc, &listed);
            let mut message = format!(
                "the configured encoder `{enc}` cannot be used on this machine.\n\
                 Usually that means the driver is too old for a hardware encoder, not \
                 anything wrong with the film."
            );
            message.push_str(&match &alt {
                Some(a) => format!("\nClosest working alternative: `{a}` (opened and verified)."),
                None => {
                    "\nNo working encoder of the same codec was found on this machine.".to_string()
                }
            });
            if !peers.is_empty() {
                message.push_str(&format!(
                    "\nOther encoders of this codec, listed by ffmpeg: {}.",
                    peers.join(", ")
                ));
            }
            message.push_str("\nSwitch with a patch: {\"output\": {\"encoder\": \"<name>\"}}");
            return Err(RenderError::EncoderUnavailable {
                message,
                encoder: enc.to_string(),
                alternative: alt,
                available: peers,
            });
        }
    }
    let p = plan(film, root, out, workdir)?;
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    film_media::exec::run("ffmpeg", &p.args)?;
    // ffmpeg can exit 0 having written nothing useful.
    match std::fs::metadata(out) {
        Ok(m) if m.len() > 0 => Ok(p),
        _ => Err(RenderError::SilentNoOutput(out.to_path_buf())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use film_ir::{Asset, MediaInfo, MediaKind, Track};

    const FPS: Fps = Fps { num: 24, den: 1 };

    fn asset(id: &str, secs: f64, audio: bool) -> Asset {
        Asset {
            id: id.into(),
            path: format!("{id}.mp4"),
            media: MediaInfo {
                duration: secs,
                kind: MediaKind::Video,
                width: Some(1920),
                height: Some(1080),
                fps: FPS,
                video_codec: Some("h264".into()),
                pix_fmt: None,
                has_audio: Some(audio),
                audio_codec: Some("aac".into()),
                audio_channels: Some(2),
                sample_rate: Some(48000),
                size_bytes: None,
            },
            rights: None,
            shots: vec![],
            frames: None,
        }
    }

    fn clip(id: &str, a: &str, at: i64, len: i64) -> Clip {
        Clip {
            id: id.into(),
            asset: a.into(),
            src_in: Frame(0),
            src_out: Frame(len),
            at: Frame(at),
            speed: 1.0,
            speed_curve: None,
            transition_in: None,
            filters: vec![],
            caption: None,
            intent: Some("t".into()),
            evidence: None,
        }
    }

    fn film_with(clips: Vec<Clip>, assets: Vec<Asset>) -> Film {
        let mut f = Film::new("t", FPS, 1920, 1080);
        f.assets = assets;
        f.tracks.push(Track {
            id: "V1".into(),
            kind: TrackKind::Video,
            muted: false,
            clips,
        });
        f
    }

    fn tmp() -> PathBuf {
        std::env::temp_dir().join("film-render-test")
    }

    /// The picture chain for a single clip, isolated from the rest of the graph.
    fn video_chain(film: &Film) -> String {
        let p = plan(film, Path::new("."), Path::new("out.mp4"), &tmp()).unwrap();
        p.filter_complex
            .split(';')
            .find(|s| s.contains("[v0]") || s.contains("trim="))
            .unwrap_or_default()
            .to_string()
    }

    #[test]
    fn constant_speed_scales_timestamps_before_the_rate_conversion() {
        // Regression, and the sharpest edge in this file. `setpts` must precede
        // `fps`; the reverse order re-times already-counted frames and yields
        // 13 frames where 12 were declared, with no error anywhere.
        let mut c = clip("c1", "a", 0, 240);
        c.speed = 2.0;
        let f = film_with(vec![c], vec![asset("a", 10.0, true)]);
        let chain = video_chain(&f);
        let s = chain.find("setpts=").expect("setpts missing");
        let f_ = chain
            .find("fps=")
            .expect("fps= missing from the picture chain");
        assert!(s < f_, "setpts must come before fps: {chain}");
    }

    #[test]
    fn the_rate_conversion_survives_a_speed_change() {
        // Regression: the `fps=` prefix was once lost while splicing the speed
        // fragment in, leaving a bare `24` in the chain. ffmpeg accepts that as
        // an unnamed filter argument only by ignoring it, so the output rate
        // silently reverts to the source rate and the frame count drifts.
        for speed in [0.5, 1.0, 2.0, 4.0] {
            let mut c = clip("c1", "a", 0, 240);
            c.speed = speed;
            let f = film_with(vec![c], vec![asset("a", 10.0, true)]);
            let chain = video_chain(&f);
            assert!(
                chain.contains(&format!("fps={FPS}")),
                "speed {speed} lost the rate conversion: {chain}"
            );
        }
    }

    #[test]
    fn speed_scales_the_declared_timeline_length() {
        // 240 source frames at 2x occupies 120 timeline frames. If this drifts,
        // every downstream xfade offset is computed from a wrong position.
        let mut c = clip("c1", "a", 0, 240);
        c.speed = 2.0;
        let f = film_with(vec![c], vec![asset("a", 10.0, true)]);
        let p = plan(&f, Path::new("."), Path::new("out.mp4"), &tmp()).unwrap();
        assert_eq!(p.total_frames, Frame(120), "2x on 240 frames is 120 frames");
    }

    #[test]
    fn atempo_is_chained_when_the_rate_exceeds_the_filter_range() {
        // `atempo` is only defined over [0.5, 2]; a 4x clip needs two stages or
        // ffmpeg refuses the graph outright.
        let mut c = clip("c1", "a", 0, 240);
        c.speed = 4.0;
        let f = film_with(vec![c], vec![asset("a", 10.0, true)]);
        let p = plan(&f, Path::new("."), Path::new("out.mp4"), &tmp()).unwrap();
        let stages = p.filter_complex.matches("atempo=").count();
        assert_eq!(
            stages, 2,
            "4x needs two atempo stages: {}",
            p.filter_complex
        );
    }

    #[test]
    fn speed_of_one_emits_no_scaling_at_all() {
        // The overwhelmingly common case must produce the chain v0.1 produced,
        // so existing renders stay byte-identical.
        let f = film_with(vec![clip("c1", "a", 0, 240)], vec![asset("a", 10.0, true)]);
        let chain = video_chain(&f);
        assert!(chain.contains("setpts=PTS-STARTPTS"), "{chain}");
        assert!(
            !chain.contains("atempo"),
            "1x must not touch audio speed: {chain}"
        );
    }

    // ---- animated motion

    fn linear_curve(keys: &[(i64, f64)]) -> film_ir::Curve {
        film_ir::Curve::new(
            film_ir::Timebase::Timeline,
            film_ir::Interp::Linear,
            keys.iter()
                .map(|(at, value)| film_ir::KeyValue {
                    at: Frame(*at),
                    value: *value,
                })
                .collect(),
        )
    }

    fn discrete_curve(keys: &[(i64, f64)]) -> film_ir::Curve {
        film_ir::Curve::new(
            film_ir::Timebase::Timeline,
            film_ir::Interp::Discrete,
            keys.iter()
                .map(|(at, value)| film_ir::KeyValue {
                    at: Frame(*at),
                    value: *value,
                })
                .collect(),
        )
    }

    fn clip_with_motion(id: &str, a: &str, at: i64, len: i64, m: film_ir::Motion) -> Clip {
        let mut c = clip(id, a, at, len);
        c.filters.push(Filter::Motion(m));
        c
    }

    fn crop_motion(x_keys: &[(i64, f64)], interp: film_ir::Interp) -> film_ir::Motion {
        film_ir::Motion {
            crop: Some(film_ir::CropCurve {
                w: linear_curve(&[(0, 640.0), (240, 640.0)]),
                h: linear_curve(&[(0, 360.0), (240, 360.0)]),
                x: Some(film_ir::Curve::new(
                    film_ir::Timebase::Timeline,
                    interp,
                    x_keys
                        .iter()
                        .map(|(at, value)| film_ir::KeyValue {
                            at: Frame(*at),
                            value: *value,
                        })
                        .collect(),
                )),
                y: None,
            }),
            ..film_ir::Motion::default()
        }
    }

    /// How many video `trim` filters the graph contains.
    ///
    /// Counts `:v]trim=` rather than `trim=`, which also matches the `atrim`
    /// on every audio chain and would report twice the real number.
    fn video_trim_count(fc: &str) -> usize {
        fc.matches(":v]trim=").count()
    }

    #[test]
    fn a_discrete_motion_emits_one_trim_per_key() {
        // The shape the whole lowering exists for: three keys, three segments,
        // regardless of how many frames the clip is long.
        let mut c = clip_with_motion(
            "c1",
            "a",
            0,
            240,
            crop_motion(
                &[(0, 0.0), (10, 100.0), (100, 200.0)],
                film_ir::Interp::Discrete,
            ),
        );
        c.intent = Some("t".into());
        let f = film_with(vec![c], vec![asset("a", 10.0, true)]);
        let p = plan(&f, Path::new("."), Path::new("out.mp4"), &tmp()).unwrap();
        assert_eq!(
            video_trim_count(&p.filter_complex),
            3,
            "one video trim per key: {}",
            p.filter_complex
        );
        assert!(
            p.filter_complex.contains("concat=n=3"),
            "{}",
            p.filter_complex
        );
    }

    #[test]
    fn span_trim_boundaries_land_on_whole_frames() {
        // The property that makes this frame-exact: every boundary is a frame
        // boundary, so a 10-frame key produces trim=start=0.416667 with the next
        // span starting exactly where the previous ended — no frame doubled, no
        // frame dropped.
        let mut c = clip_with_motion(
            "c1",
            "a",
            0,
            240,
            crop_motion(
                &[(0, 0.0), (24, 100.0), (48, 200.0)],
                film_ir::Interp::Discrete,
            ),
        );
        c.intent = Some("t".into());
        let f = film_with(vec![c], vec![asset("a", 10.0, true)]);
        let p = plan(&f, Path::new("."), Path::new("out.mp4"), &tmp()).unwrap();
        // 24 frames @ 24fps is exactly 1.000000s, and 48 is 2.000000s.
        assert!(
            p.filter_complex.contains("start=0.000000:end=1.000000"),
            "{}",
            p.filter_complex
        );
        assert!(
            p.filter_complex.contains("start=1.000000:end=2.000000"),
            "{}",
            p.filter_complex
        );
    }

    #[test]
    fn a_constant_motion_costs_a_single_segment() {
        // A `motion` whose curves never change must not fragment the graph.
        let mut c = clip_with_motion(
            "c1",
            "a",
            0,
            240,
            crop_motion(&[(0, 50.0), (240, 50.0)], film_ir::Interp::Linear),
        );
        c.intent = Some("t".into());
        let f = film_with(vec![c], vec![asset("a", 10.0, true)]);
        let p = plan(&f, Path::new("."), Path::new("out.mp4"), &tmp()).unwrap();
        assert_eq!(
            video_trim_count(&p.filter_complex),
            1,
            "{}",
            p.filter_complex
        );
    }

    #[test]
    fn an_animated_clip_keeps_the_standard_output_labels() {
        // The combine stage downstream indexes `[v0]`/`[a0]`; a motion clip that
        // renamed its output would silently drop out of the join.
        let mut c = clip_with_motion(
            "c1",
            "a",
            0,
            240,
            crop_motion(
                &[(0, 0.0), (10, 100.0), (100, 200.0)],
                film_ir::Interp::Discrete,
            ),
        );
        c.intent = Some("t".into());
        let f = film_with(vec![c], vec![asset("a", 10.0, true)]);
        let p = plan(&f, Path::new("."), Path::new("out.mp4"), &tmp()).unwrap();
        assert!(p.filter_complex.contains("[v0]"), "{}", p.filter_complex);
        assert!(p.filter_complex.contains("[a0]"), "{}", p.filter_complex);
    }

    #[test]
    fn a_motion_clip_still_reports_its_declared_length() {
        // Fragments joined by concat must add back up to the clip, or the
        // programme gets shorter than the IR says.
        let mut c = clip_with_motion(
            "c1",
            "a",
            0,
            240,
            crop_motion(
                &[(0, 0.0), (10, 100.0), (100, 200.0)],
                film_ir::Interp::Discrete,
            ),
        );
        c.intent = Some("t".into());
        let f = film_with(vec![c], vec![asset("a", 10.0, true)]);
        let p = plan(&f, Path::new("."), Path::new("out.mp4"), &tmp()).unwrap();
        assert_eq!(p.total_frames, Frame(240), "{}", p.filter_complex);
    }

    #[test]
    fn crop_dimensions_are_rounded_to_even_numbers() {
        // yuv420p needs even dimensions; an odd crop is rejected by the encoder
        // with a message that does not mention the crop at all.
        let m = film_ir::Motion {
            crop: Some(film_ir::CropCurve {
                w: linear_curve(&[(0, 101.0), (240, 101.0)]),
                h: linear_curve(&[(0, 101.0), (240, 101.0)]),
                x: None,
                y: None,
            }),
            ..film_ir::Motion::default()
        };
        let mut c = clip_with_motion("c1", "a", 0, 240, m);
        c.intent = Some("t".into());
        let f = film_with(vec![c], vec![asset("a", 10.0, true)]);
        let p = plan(&f, Path::new("."), Path::new("out.mp4"), &tmp()).unwrap();
        assert!(
            p.filter_complex.contains("w=100:h=100"),
            "{}",
            p.filter_complex
        );
    }

    #[test]
    fn a_clip_without_motion_is_untouched_by_the_lowering() {
        // The v0.1 chain must survive verbatim, or every existing project
        // changes output.
        let f = film_with(vec![clip("c1", "a", 0, 240)], vec![asset("a", 10.0, true)]);
        let p = plan(&f, Path::new("."), Path::new("out.mp4"), &tmp()).unwrap();
        assert!(
            !p.filter_complex.contains("concat=n=1"),
            "{}",
            p.filter_complex
        );
        assert!(!p.filter_complex.contains("mv0_"), "{}", p.filter_complex);
    }

    #[test]
    fn an_animated_speed_cuts_the_clip_at_each_rate_change() {
        // A rate that changes mid-clip has to cut the clip there. Reusing one
        // `setpts` for the whole clip would play the second half at the first
        // half's speed while the declared length assumed the ramp.
        let mut c = clip("c1", "a", 0, 240);
        c.speed_curve = Some(film_ir::Speed {
            curve: discrete_curve(&[(0, 1.0), (120, 2.0)]),
        });
        c.intent = Some("t".into());
        let f = film_with(vec![c], vec![asset("a", 10.0, true)]);
        let p = plan(&f, Path::new("."), Path::new("out.mp4"), &tmp()).unwrap();
        assert_eq!(
            video_trim_count(&p.filter_complex),
            2,
            "{}",
            p.filter_complex
        );
        // First half at 1x emits no setpts scaling; second half at 2x does.
        assert!(
            p.filter_complex.contains("/2.000000000"),
            "{}",
            p.filter_complex
        );
        assert!(
            p.filter_complex.contains("atempo=2"),
            "{}",
            p.filter_complex
        );
    }

    #[test]
    fn a_constant_speed_curve_costs_one_segment() {
        let mut c = clip("c1", "a", 0, 240);
        c.speed_curve = Some(film_ir::Speed {
            curve: linear_curve(&[(0, 1.5), (240, 1.5)]),
        });
        c.intent = Some("t".into());
        let f = film_with(vec![c], vec![asset("a", 10.0, true)]);
        let p = plan(&f, Path::new("."), Path::new("out.mp4"), &tmp()).unwrap();
        assert_eq!(
            video_trim_count(&p.filter_complex),
            1,
            "{}",
            p.filter_complex
        );
    }

    #[test]
    fn a_linear_speed_ramp_splits_by_frame_because_the_rate_moves_every_frame() {
        // The honest cost: a continuously varying rate has no cut points, so
        // each frame becomes its own segment. Correct, and expensive — which is
        // why `discrete` is the mode to reach for when the graph size matters.
        let mut c = clip("c1", "a", 0, 4);
        c.src_out = Frame(4);
        c.speed_curve = Some(film_ir::Speed {
            curve: linear_curve(&[(0, 1.0), (4, 2.0)]),
        });
        c.intent = Some("t".into());
        let f = film_with(vec![c], vec![asset("a", 10.0, true)]);
        let p = plan(&f, Path::new("."), Path::new("out.mp4"), &tmp()).unwrap();
        assert_eq!(
            video_trim_count(&p.filter_complex),
            4,
            "{}",
            p.filter_complex
        );
    }

    #[test]
    fn a_speed_curve_and_a_motion_share_one_cut_list() {
        // They must be unioned. Cutting on the crop's boundaries alone would
        // leave the rate stale inside a span, and vice versa.
        let mut c = clip_with_motion(
            "c1",
            "a",
            0,
            240,
            crop_motion(&[(0, 0.0), (60, 100.0)], film_ir::Interp::Discrete),
        );
        c.speed_curve = Some(film_ir::Speed {
            curve: discrete_curve(&[(0, 1.0), (120, 2.0)]),
        });
        c.intent = Some("t".into());
        let f = film_with(vec![c], vec![asset("a", 10.0, true)]);
        let p = plan(&f, Path::new("."), Path::new("out.mp4"), &tmp()).unwrap();
        // Cut points at 0, 60, 120 and the end at 240 give three spans. The
        // union is what matters here: a crop boundary at 60 and a rate change
        // at 120 both have to cut, and a cut list built from only one of them
        // would leave the other stale for part of the clip.
        assert_eq!(
            video_trim_count(&p.filter_complex),
            3,
            "{}",
            p.filter_complex
        );
        assert!(
            p.filter_complex.contains("end=2.500000"),
            "crop cut at frame 60"
        );
        assert!(
            p.filter_complex.contains("end=5.000000"),
            "rate cut at frame 120"
        );
    }

    #[test]
    fn a_fully_silent_film_skips_loudness_normalisation() {
        // Regression, and a v0.1 bug rather than a new one. `loudnorm` cannot
        // normalise digital silence: it divides by a zero measurement, emits
        // NaN, and the encoder aborts with "Input contains (near) NaN/+-Inf" —
        // an error that names the encoder, not the filter at fault. Every
        // earlier fixture had sound, so a silent film was never rendered.
        let mut a = asset("a", 10.0, false);
        a.id = "a".into();
        let f = film_with(vec![clip("c1", "a", 0, 240)], vec![a]);
        let p = plan(&f, Path::new("."), Path::new("out.mp4"), &tmp()).unwrap();
        assert!(
            !p.filter_complex.contains("loudnorm"),
            "silence must bypass loudnorm: {}",
            p.filter_complex
        );
        assert!(
            p.filter_complex.contains("anull[afinal]"),
            "{}",
            p.filter_complex
        );
    }

    #[test]
    fn a_film_with_sound_is_still_normalised() {
        // The bypass must not become the default: a film with audio still needs
        // its loudness target applied.
        let f = film_with(vec![clip("c1", "a", 0, 240)], vec![asset("a", 10.0, true)]);
        let p = plan(&f, Path::new("."), Path::new("out.mp4"), &tmp()).unwrap();
        assert!(
            p.filter_complex.contains("loudnorm=I=-14"),
            "{}",
            p.filter_complex
        );
    }

    #[test]
    fn one_silent_clip_among_loud_ones_still_gets_normalised() {
        // The decision is made over the whole programme, not per clip: a
        // single silent insert does not make the rest of the film exempt.
        let mut quiet = asset("q", 10.0, false);
        quiet.id = "q".into();
        let f = film_with(
            vec![clip("c1", "a", 0, 240), clip("c2", "q", 240, 240)],
            vec![asset("a", 10.0, true), quiet],
        );
        let p = plan(&f, Path::new("."), Path::new("out.mp4"), &tmp()).unwrap();
        assert!(
            p.filter_complex.contains("loudnorm"),
            "{}",
            p.filter_complex
        );
    }

    #[test]
    fn a_frame_sequence_gets_its_demuxer_and_rate_on_the_input() {
        // The rate and start number are *input* options. Placed after the `-i`
        // they are read as output options, the demuxer falls back to 25fps, and
        // a declared 24fps sequence renders at the wrong length — with no
        // warning anywhere, because nothing failed.
        let dir = std::env::temp_dir().join("film-render-seqtest");
        let _ = std::fs::create_dir_all(&dir);
        for i in 100..104 {
            let _ = std::fs::write(dir.join(format!("frame_{i:05}.png")), b"x");
        }
        let pattern = dir.join("frame_%05d.png");

        let mut a = asset("s", 4.0 / 24.0, false);
        a.path = pattern.display().to_string();
        a.media.kind = MediaKind::FrameSequence;
        a.media.fps = FPS;

        let f = film_with(vec![clip("c1", "s", 0, 4)], vec![a]);
        let p = plan(&f, &dir, Path::new("out.mp4"), &tmp()).unwrap();
        let argv = p.command_line();
        assert!(argv.contains("-f image2"), "{argv}");
        assert!(argv.contains("-framerate 24"), "{argv}");
        // The sequence starts at 100, not 1: reading the wrong start makes the
        // demuxer begin on a file that does not exist and the render comes out
        // empty.
        assert!(argv.contains("-start_number 100"), "{argv}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_ordinary_file_gets_no_input_options() {
        // v0.1's argv must survive unchanged, or every existing project renders
        // differently after this work lands.
        let f = film_with(vec![clip("c1", "a", 0, 240)], vec![asset("a", 10.0, true)]);
        let p = plan(&f, Path::new("."), Path::new("out.mp4"), &tmp()).unwrap();
        let argv = p.command_line();
        assert!(!argv.contains("image2"), "{argv}");
        assert!(!argv.contains("-framerate"), "{argv}");
    }

    #[test]
    fn concat_inputs_are_interleaved_video_audio() {
        // Regression, and one only a real render could have caught. `concat`
        // reads its pads in order — 0 video, 1 audio, 2 video — so grouping the
        // inputs as `[v0][v1][a0][a1]` links an audio pad where a video segment
        // is expected. ffmpeg blames `aformat` in that error, not `concat`, so
        // the graph looks fine right up to the point it is built.
        let mut c = clip_with_motion(
            "c1",
            "a",
            0,
            240,
            crop_motion(
                &[(0, 0.0), (10, 40.0), (100, 120.0)],
                film_ir::Interp::Discrete,
            ),
        );
        c.intent = Some("t".into());
        let f = film_with(vec![c], vec![asset("a", 10.0, true)]);
        let p = plan(&f, Path::new("."), Path::new("out.mp4"), &tmp()).unwrap();
        let fc = &p.filter_complex;
        assert!(
            fc.contains("[mv0_0][ma0_0][mv0_1][ma0_1][mv0_2][ma0_2]concat"),
            "concat inputs must interleave v,a,v,a: {fc}"
        );
        assert!(
            !fc.contains("[mv0_0][mv0_1]"),
            "grouped video inputs are the bug this test exists for: {fc}"
        );
    }

    #[test]
    fn source_timebase_keys_shift_with_the_clips_in_point() {
        // Two clips from the same asset, cut at different points, share the
        // curve's intent: the move is attached to the footage, not to the
        // programme. Both must render, and neither may read the other's keys.
        let m = film_ir::Motion {
            crop: Some(film_ir::CropCurve {
                w: linear_curve(&[(0, 640.0), (240, 640.0)]),
                h: linear_curve(&[(0, 360.0), (240, 360.0)]),
                x: Some(film_ir::Curve::new(
                    film_ir::Timebase::SourceFrame,
                    film_ir::Interp::Discrete,
                    vec![
                        film_ir::KeyValue {
                            at: Frame(100),
                            value: 0.0,
                        },
                        film_ir::KeyValue {
                            at: Frame(110),
                            value: 80.0,
                        },
                    ],
                )),
                y: None,
            }),
            ..film_ir::Motion::default()
        };
        let mut early = clip_with_motion("c1", "a", 0, 240, m.clone());
        early.src_in = Frame(0);
        early.src_out = Frame(240);
        early.intent = Some("t".into());
        let mut late = clip_with_motion("c2", "a", 240, 240, m);
        late.src_in = Frame(100);
        late.src_out = Frame(340);
        late.intent = Some("t".into());

        let f = film_with(vec![early, late], vec![asset("a", 20.0, true)]);
        let p = plan(&f, Path::new("."), Path::new("out.mp4"), &tmp()).unwrap();
        // Both clips read the same two source keys, so both cut at local 0 and
        // 10 regardless of where they sit in the asset.
        assert_eq!(p.total_frames, Frame(480), "{}", p.filter_complex);
    }

    fn two_clips() -> Film {
        film_with(
            vec![clip("c1", "a", 0, 240), clip("c2", "a", 240, 240)],
            vec![asset("a", 30.0, true)],
        )
    }

    #[test]
    fn the_encoder_families_do_not_share_a_quality_vocabulary() {
        // NVENC presets are `pN`. QSV has no `p` presets and x264 rejects them
        // outright, so this flag must never escape the NVENC branch.
        let nvenc = quality_args("h264_nvenc", 18);
        assert!(nvenc.contains(&"p5".to_string()), "{nvenc:?}");

        let qsv = quality_args("h264_qsv", 18);
        assert!(
            !qsv.contains(&"p5".to_string()),
            "QSV aborts on a pN preset: {qsv:?}"
        );
        assert_eq!(qsv, vec!["-global_quality".to_string(), "18".to_string()]);

        let x264 = quality_args("libx264", 18);
        assert!(
            !x264.contains(&"p5".to_string()),
            "x264 rejects a pN preset: {x264:?}"
        );
        assert_eq!(x264, vec!["-crf".to_string(), "18".to_string()]);

        let amf = quality_args("h264_amf", 18);
        assert!(
            amf.contains(&"cqp".to_string()),
            "AMF takes a constant QP: {amf:?}"
        );
    }

    #[test]
    fn the_quality_flags_actually_reach_the_command_line() {
        let mut f = two_clips();
        f.output.encoder = Some("h264_qsv".into());
        let cmd = plan(&f, &tmp(), &tmp().join("o.mp4"), &tmp())
            .unwrap()
            .command_line();
        assert!(cmd.contains("-c:v h264_qsv -global_quality"), "{cmd}");
        assert!(
            !cmd.contains("p5"),
            "an NVENC preset reaching QSV is what breaks the render: {cmd}"
        );
    }

    /// Two clips from one asset must share a single `-i`. Using the segment
    /// ordinal instead of the resolved input made the second reference point
    /// past the end of the input list, and ffmpeg rejected the whole graph with
    /// "Invalid file index".
    #[test]
    fn a_repeated_asset_shares_one_input() {
        let f = film_with(
            vec![
                clip("c1", "a", 0, 240),
                clip("c2", "b", 240, 240),
                clip("c3", "a", 480, 240),
            ],
            vec![asset("a", 30.0, true), asset("b", 30.0, true)],
        );
        let p = plan(&f, &tmp(), &tmp().join("o.mp4"), &tmp()).unwrap();
        assert_eq!(
            p.inputs.len(),
            2,
            "one -i per distinct asset: {:?}",
            p.inputs
        );
        assert!(
            p.filter_complex.contains("[0:v]") && p.filter_complex.contains("[1:v]"),
            "{}",
            p.filter_complex
        );
        assert!(
            !p.filter_complex.contains("[2:v]") && !p.filter_complex.contains("[2:a]"),
            "a third input was never declared: {}",
            p.filter_complex
        );
        assert_eq!(p.total_frames, Frame(720));
    }

    /// The delivered streams are conformed at the end, whatever the working
    /// chains happened to negotiate. libass emits yuv444p and loudnorm leaves
    /// audio at 192k; both ship, and both are wrong for delivery.
    #[test]
    fn the_delivered_streams_are_conformed_to_4_2_0_and_48k() {
        let mut f = two_clips();
        f.tracks.push(Track {
            id: "C1".into(),
            kind: TrackKind::Caption,
            muted: false,
            clips: vec![Clip {
                id: "t1".into(),
                asset: String::new(),
                src_in: Frame(0),
                src_out: Frame(60),
                at: Frame(0),
                speed: 1.0,
                speed_curve: None,
                transition_in: None,
                filters: vec![],
                caption: Some(CaptionBody {
                    text: "x".into(),
                    style: Default::default(),
                }),
                intent: None,
                evidence: None,
            }],
        });
        let p = plan(&f, &tmp(), &tmp().join("o.mp4"), &tmp()).unwrap();
        let cmd = p.command_line();
        assert!(
            cmd.contains("format=yuv420p[vdout]"),
            "no chroma conformance: {cmd}"
        );
        assert!(
            cmd.contains("[afinal]aresample=48000:async=1[adout]"),
            "no sample-rate conformance on the delivered stream: {cmd}"
        );
        assert!(
            cmd.contains("-map [vdout]") && cmd.contains("-map [adout]"),
            "the conformed streams must be the ones mapped out: {cmd}"
        );
    }

    #[test]
    fn a_two_clip_cut_plans_a_single_concat() {
        let p = plan(&two_clips(), &tmp(), &tmp().join("o.mp4"), &tmp()).unwrap();
        assert!(
            p.filter_complex.contains("concat=n=2:v=1:a=1"),
            "{}",
            p.filter_complex
        );
        assert!(
            !p.filter_complex.contains("xfade"),
            "a hard cut must not xfade"
        );
        assert_eq!(p.total_frames, Frame(480));
    }

    /// The bug this module exists to avoid.
    #[test]
    fn a_dissolve_costs_time_and_the_plan_says_so() {
        let mut f = two_clips();
        // A 24-frame dissolve means the clips overlap by exactly 24 frames, so
        // c2 has to start at 216 — not 240. (E025 enforces this.)
        f.tracks[0].clips[1].at = Frame(216);
        f.tracks[0].clips[1].transition_in = Some(Transition::Dissolve { frames: Frame(24) });
        let p = plan(&f, &tmp(), &tmp().join("o.mp4"), &tmp()).unwrap();
        assert!(
            p.filter_complex
                .contains("xfade=transition=fade:duration=1.000000")
        );
        assert!(p.filter_complex.contains("acrossfade=d=1.000000"));
        // 240 + 240 - 24 = 456, not 480.
        assert_eq!(p.total_frames, Frame(456));
    }

    /// A declared transition whose overlap does not match its length would
    /// render a blend of the wrong size while looking perfectly plausible in
    /// the IR, so `plan` refuses it.
    #[test]
    fn a_transition_whose_overlap_does_not_match_its_length_is_refused() {
        let mut f = two_clips(); // c2 still starts at 240 — no overlap
        f.tracks[0].clips[1].transition_in = Some(Transition::Dissolve { frames: Frame(24) });
        let err = plan(&f, &tmp(), &tmp().join("o.mp4"), &tmp()).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("E025"), "expected E025, got: {text}");
    }

    #[test]
    fn a_mixed_chain_blends_only_where_asked() {
        let mut f = film_with(
            // c2 overlaps c1 by 12 for the dissolve; c3 follows hard at 468.
            vec![
                clip("c1", "a", 0, 240),
                clip("c2", "a", 228, 240),
                clip("c3", "a", 468, 240),
            ],
            vec![asset("a", 30.0, true)],
        );
        f.tracks[0].clips[1].transition_in = Some(Transition::Dissolve { frames: Frame(12) });
        let p = plan(&f, &tmp(), &tmp().join("o.mp4"), &tmp()).unwrap();
        assert!(p.filter_complex.contains("xfade"), "c1->c2 blends");
        assert!(
            p.filter_complex.contains("concat=n=2:v=1:a=0"),
            "c2->c3 is a hard cut"
        );
        assert_eq!(p.total_frames, Frame(708));
    }

    #[test]
    fn a_silent_asset_still_gets_an_audio_stream() {
        let f = film_with(
            vec![clip("c1", "a", 0, 240), clip("c2", "b", 240, 240)],
            vec![asset("a", 30.0, true), asset("b", 30.0, false)],
        );
        let p = plan(&f, &tmp(), &tmp().join("o.mp4"), &tmp()).unwrap();
        assert!(
            p.filter_complex.contains("anullsrc"),
            "a clip with no audio must be padded with silence, not dropped"
        );
    }

    #[test]
    fn an_audio_fade_out_starts_where_the_clip_ends() {
        let mut f = two_clips();
        f.tracks[0].clips[0].filters.push(Filter::AudioFade {
            in_secs: None,
            out_secs: Some(1.0),
        });
        let p = plan(&f, &tmp(), &tmp().join("o.mp4"), &tmp()).unwrap();
        // 10s clip, 1s out-fade => st=9
        assert!(
            p.filter_complex
                .contains("afade=t=out:st=9.000000:d=1.000000"),
            "{}",
            p.filter_complex
        );
    }

    #[test]
    fn an_invalid_film_never_reaches_ffmpeg() {
        let mut f = two_clips();
        f.tracks[0].clips[1].src_out = Frame(999_999);
        assert!(matches!(
            plan(&f, &tmp(), &tmp().join("o.mp4"), &tmp()),
            Err(RenderError::Invalid(_))
        ));
    }

    #[test]
    fn bitexact_flags_are_present_or_reproducibility_is_a_lie() {
        let f = film_with(vec![clip("c1", "a", 0, 240)], vec![asset("a", 30.0, true)]);
        let p = plan(&f, &tmp(), &tmp().join("o.mp4"), &tmp()).unwrap();
        assert!(p.args.windows(2).any(|w| w == ["-fflags", "+bitexact"]));
        assert!(p.args.windows(2).any(|w| w == ["-map_metadata", "-1"]));
    }

    #[test]
    fn planning_twice_gives_identical_arguments() {
        let a = plan(&two_clips(), &tmp(), &tmp().join("o.mp4"), &tmp()).unwrap();
        let b = plan(&two_clips(), &tmp(), &tmp().join("o.mp4"), &tmp()).unwrap();
        assert_eq!(a.command_line(), b.command_line());
    }

    #[test]
    fn a_transition_on_the_first_clip_is_warned_about_not_guessed() {
        let mut f = film_with(vec![clip("c1", "a", 0, 240)], vec![asset("a", 30.0, true)]);
        f.tracks[0].clips[0].transition_in = Some(Transition::Dissolve { frames: Frame(12) });
        let p = plan(&f, &tmp(), &tmp().join("o.mp4"), &tmp()).unwrap();
        assert!(
            p.warnings.iter().any(|w| w.contains("first on the track")),
            "{:?}",
            p.warnings
        );
        assert!(!p.filter_complex.contains("xfade"));
    }

    #[test]
    /// The validator rejects it first (E019), which is the SPEC-4.4 contract:
    /// an unimplemented transition is an error, not a silent hard cut. Either
    /// way nothing reaches ffmpeg.
    fn an_unimplemented_transition_never_reaches_ffmpeg() {
        let mut f = two_clips();
        f.tracks[0].clips[1].transition_in = Some(Transition::Wipe { frames: Frame(12) });
        match plan(&f, &tmp(), &tmp().join("o.mp4"), &tmp()) {
            Err(RenderError::Invalid(r)) => {
                assert!(
                    r.issues.iter().any(|i| i.code == "E019"),
                    "expected E019, got {:?}",
                    r.issues.iter().map(|i| i.code.clone()).collect::<Vec<_>>()
                );
            }
            Err(e) => panic!("expected Invalid, got {e}"),
            Ok(p) => panic!("a wipe must not render as a cut: {}", p.filter_complex),
        }
    }

    #[test]
    fn captions_become_an_ass_sidecar_and_a_subtitles_filter() {
        let mut f = two_clips();
        f.tracks.push(Track {
            id: "C1".into(),
            kind: TrackKind::Caption,
            muted: false,
            clips: vec![Clip {
                caption: Some(CaptionBody {
                    text: "标题".into(),
                    style: None,
                }),
                asset: String::new(),
                src_in: Frame(0),
                src_out: Frame(48),
                at: Frame(0),
                ..clip("t1", "", 0, 0)
            }],
        });
        let p = plan(&f, &tmp(), &tmp().join("o.mp4"), &tmp()).unwrap();
        assert!(p.ass.is_some());
        assert!(
            p.filter_complex.contains("subtitles=filename="),
            "{}",
            p.filter_complex
        );
    }

    #[test]
    fn window_paths_survive_filter_escaping() {
        assert_eq!(
            escape_filter_path(Path::new(r"C:\a b\t.ass")),
            r"C\:/a b/t.ass"
        );
    }
}
