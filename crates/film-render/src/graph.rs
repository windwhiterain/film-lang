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
use film_ir::{
    Asset, CaptionBody, Clip, Film, Filter, Fps, Frame, TrackKind, Transition, validate,
};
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

/// How an animated clip's geometry is spelled for ffmpeg.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lowering {
    /// One chain per span, geometry as a constant. Correct for every curve the
    /// IR accepts, and the reason a long film can exhaust memory: a `linear`
    /// curve changes on every frame, so this is one chain per frame.
    Constant,
    /// One chain per run of frames that share a filter shape, geometry as a
    /// per-frame expression. Chains scale with the *keyframes* instead, which
    /// is what makes render memory independent of film length.
    Expression,
}

/// How a frame is put back onto the output canvas.
///
/// One definition, used both by the per-frame lowering (which picks one per
/// span) and by the expression lowering (which emits the same filter text for a
/// whole run). They are the same set of filters written the same way, so the two
/// paths cannot drift: a run whose finish is [`Self::Crop`] emits the identical
/// `crop` the span version would have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finish {
    /// Aspect-preserving fit, then pad. Also the finish for anything that has
    /// changed the frame's own size — a rotation re-grows the frame, and a fit
    /// placed anywhere but last is undone by it.
    Fit,
    /// The scaled frame overflows the canvas: keep the magnified middle.
    Crop,
    /// The scaled frame is smaller than the canvas: centre it on black.
    Pad,
    /// One axis over, one under. Only the aspect-preserving fit satisfies both,
    /// and it letterboxes on whichever axis is short.
    Aspect,
}

impl Finish {
    /// Which finish a frame of this size needs.
    fn of_scaled(w: u32, h: u32, sw: u32, sh: u32) -> Finish {
        if sw >= w && sh >= h {
            Finish::Crop
        } else if sw <= w && sh <= h {
            Finish::Pad
        } else {
            Finish::Aspect
        }
    }

    /// The filters, spelled out.
    fn chain(self, w: u32, h: u32) -> String {
        match self {
            Finish::Fit => format!(
                "scale={w}:{h}:force_original_aspect_ratio=decrease,\
                 pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=black,setsar=1,format=yuv420p"
            ),
            Finish::Crop => format!("crop={w}:{h},setsar=1"),
            Finish::Pad => {
                format!("pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=black,setsar=1")
            }
            Finish::Aspect => format!(
                "scale={w}:{h}:force_original_aspect_ratio=decrease,\
                 pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=black,setsar=1"
            ),
        }
    }
}

/// The full filter shape a frame is rendered through.
///
/// Every field here decides whether a filter appears in the chain at all, not
/// just what it is set to: a scale of exactly 1.0 emits no `scale` filter, and a
/// rotation of exactly 0 emits no `rotate` filter. The expression path cuts a
/// clip wherever any of those flips, so a whole run really does share one chain
/// shape — which is the property the memory bound rests on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChainShape {
    pub finish: Finish,
    pub scale_on: bool,
    pub rotate_on: bool,
}

/// An animated transform, resolved into the frames where the picture changes.
///
/// Built by [`crate::animate`] and [`motion_plan`]. Every span boundary is an
/// integer frame, which is what makes the lowered graph frame-exact rather than
/// approximately right — see that module for the measurements behind the choice.
#[derive(Debug, Clone, PartialEq)]
pub struct MotionPlan {
    /// Spans tile the clip with no gap and no overlap, in clip-local frames.
    pub spans: Vec<crate::animate::Span>,
    /// The clip's length in its own source frames, which is what the spans
    /// cover.
    pub length: Frame,
    /// How the spans carry their geometry.
    pub lowering: Lowering,
    /// The chain shape each span is rendered through, in
    /// [`Lowering::Expression`] mode. Parallel to `spans`; empty otherwise.
    pub shapes: Vec<ChainShape>,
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
    /// Where [`Self::filter_complex`] was written for `-filter_complex_script`.
    ///
    /// Owned by the plan, not by the render: `plan` is a command in its own
    /// right and writes this file without ever starting ffmpeg. The file has
    /// to exist for as long as the command line is meant to be runnable and
    /// must not outlive that, so whoever asked for the plan calls
    /// [`Self::remove_script`] when it is done with it.
    pub filter_script: PathBuf,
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

    /// Drop the scratch file the argv points at.
    ///
    /// Best effort by design: a plan that has already been used is no less
    /// correct because a leftover file could not be deleted, and failing here
    /// would report a rendering problem for a cleanup problem.
    pub fn remove_script(&self) {
        let _ = std::fs::remove_file(&self.filter_script);
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "command": self.command_line(),
            "argv": self.args,
            "inputs": self.inputs.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
            "filter_complex": self.filter_complex,
            "filter_script": self.filter_script.display().to_string(),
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

/// The film's frame rate as an ffmpeg timebase, spelled exactly.
///
/// `settb` counts ticks per second, so 24fps is `1/24` and 23.976 is
/// `1001/24000` -- both exact integers, and both frame-aligned, which `AVTB`
/// (`1/1000000`, what `concat` hands on) is not. Writing the rational rather
/// than a decimal is what keeps a settled timestamp on a frame boundary, so
/// settling changes the clock a filter reads and not where any frame lands
/// (SPEC C1).
fn frame_timebase(fps: Fps) -> String {
    format!("{}/{}", fps.den, fps.num)
}

struct Built {
    inputs: Vec<PathBuf>,
    /// Options that precede each input's `-i`, positionally matched to
    /// `inputs`. A frame sequence needs `-f image2 -framerate N -start_number
    /// M` there; an ordinary file needs nothing.
    input_args: Vec<Vec<String>>,
    filter_complex: String,
    /// Where `filter_complex` was written, for `-filter_complex_script`.
    filter_script: PathBuf,
    ass: Option<PathBuf>,
    total_frames: Frame,
    duration_secs: f64,
    segments: Vec<Segment>,
    warnings: Vec<String>,
    vout: String,
    aout: String,
}

/// Resolve a clip's animated transform into ffmpeg-shaped spans.
///
/// `None` when the clip carries no animation, so the common path pays nothing.
///
/// Otherwise this is where the two lowerings are chosen between, and the choice
/// is the difference between memory that grows with the film and memory that
/// does not. The expression path is taken whenever it is *provably* the same
/// picture; everything else falls back to one chain per value change, which is
/// heavier and always correct.
///
/// The gates are deliberately narrow, because each one exists to stop a case
/// where the two paths would silently disagree:
///
/// - **No `speed_curve`, and `speed == 1.0`.** The expression's variable is
///   `n`, the frame's index in the chain, and with a rate change the frame that
///   reaches the transform is not the source frame the curve is written against.
/// - **The asset's rate is the film's rate.** `fps=` would otherwise duplicate
///   or drop frames between the trim and the transform, and `n` would stop being
///   the source frame index.
/// - **Every curve is expressible** (see [`crate::animate::expression`]). A
///   B-spline has no closed form in ffmpeg's evaluator; neither does a curve
///   with enough keys to overrun it.
/// - **No fade from black on a multi-run clip.** The per-span path applies the
///   fade once *per span*; the expression path applies it once per run. They
///   agree only when there is one of each.
fn motion_plan(
    clip: &Clip,
    film_fps: Fps,
    asset_fps: Fps,
    w: u32,
    h: u32,
    fade_in: bool,
) -> Option<MotionPlan> {
    let motion = motion_of(clip);
    if motion.is_none_or(|m| m.is_empty()) && clip.speed_curve.is_none() {
        return None;
    }
    let length = clip.source_frames();
    if length <= Frame(0) {
        return None;
    }
    let (cw, ch) = canvas(w, h);

    let curves: Vec<&film_ir::Curve> = motion
        .into_iter()
        .flat_map(|m| m.curves().into_iter().map(|(_, c)| c))
        .chain(clip.speed_curve.as_ref().map(|sc| &sc.curve))
        .collect();

    let rate_is_identity = clip.speed_curve.is_none() && (clip.effective_speed() - 1.0).abs() < 1e-9;

    // ---- the expression lowering: measured, and it does not work.
    //
    // `scale` documents `eval=frame` with `n` as the frame number, and the
    // whole idea — collapse a shot into one chain and evaluate the geometry per
    // frame — depends on it. Measured on ffmpeg 9.0.2, it does not hold: with
    // `eval=frame` the expression returns the *same* value on every frame.
    // Probed by encoding the value as the output width
    // (`scale=w='100+100*<expr>':h=1:eval=frame`) and reading each PNG's header:
    //
    //   expr `n/19`      -> width 105 on all 20 frames   (n does not advance)
    //   expr `t*24`      -> width 100 on all 20 frames   (t is 0 throughout)
    //   expr the whole
    //   emitted ramp     -> identical width on all 20 frames
    //
    // `showinfo` on the same stream counts 0..19, so the frames really are
    // distinct; it is the expression's view of them that is frozen. The
    // consequence is concrete and was measured end to end: a 20-frame push-in
    // renders as a single fixed zoom, and every frame but the last differs from
    // the per-frame lowering by up to 255 luma levels.
    //
    // So this is **off by default**, and the per-frame lowering below is the
    // renderer. The switch exists so the measurement can be repeated against a
    // future ffmpeg without rewriting the probe: if `n` ever starts advancing,
    // turning this on is the whole change, and the frame-exactness argument for
    // it (same association as `Curve::evaluate`, so the same bits) is written
    // up in `crate::animate`.
    //
    // It is opt-in rather than deleted because a false negative here is
    // expensive: someone reads the ffmpeg documentation, believes it, and
    // ships a wrong picture. The measurement belongs in the code.
    let expression_lowering = std::env::var_os("FILM_LANG_EXPR_GEOMETRY").is_some();
    let expressible = expression_lowering
        && rate_is_identity
        && asset_fps == film_fps
        && motion.is_some_and(|m| !m.is_empty())
        && curves
            .iter()
            .all(|c| crate::animate::expression(&crate::animate::localize(c, clip), "n", length).is_some());

    if expressible {
        let (spans, shapes) = motion_runs(clip, cw, ch, length);
        if !(fade_in && spans.len() > 1) {
            return Some(MotionPlan { spans, length, lowering: Lowering::Expression, shapes });
        }
    }

    // ---- fallback: one span per frame the value changes on.
    let mut per_property: Vec<Vec<crate::animate::Span>> = Vec::new();
    for curve in curves {
        let local = crate::animate::localize(curve, clip);
        per_property.push(crate::animate::lower_curve(&local, length).spans);
    }
    let spans = crate::animate::union_spans(&per_property, length);
    Some(MotionPlan { spans, length, lowering: Lowering::Constant, shapes: Vec::new() })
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

/// Where a clip sits on the programme, in whole milliseconds of `adelay`.
///
/// `adelay` is the one filter on the sound side whose argument is a wall-clock
/// quantity rather than a frame count, so a conversion is unavoidable -- and
/// SPEC C1 says it happens on integers. The arithmetic below is `i64`
/// throughout and rounded to the nearest millisecond, so the same IR always
/// spells the same number: no `f64` anywhere on the path, and nothing that
/// could round differently on another machine.
///
/// Rounding rather than truncating matters only off the 24fps grid, where one
/// frame is 41.7ms and truncation would bias the clip half a millisecond early.
/// Either way the result is far under a frame.
fn delay_millis(frames: i64, fps: Fps) -> u64 {
    if frames <= 0 {
        return 0;
    }
    let num = fps.num as i64;
    let den = fps.den as i64;
    // Round half up: `(scaled + num/2) / num` is exact wherever the rate
    // divides evenly and within half a millisecond everywhere else.
    let scaled = frames * 1000 * den;
    ((scaled + num / 2) / num).max(0) as u64
}

/// The output canvas, as the integers every filter in a span is allowed to name.
///
/// yuv420p carries chroma at half resolution, so every encoder here rejects an
/// odd frame. The dimensions come from the document and are even-ized once, in
/// one place: a span's geometry is then decided at plan time from the IR alone,
/// never from a filter's own arithmetic, which is what makes two runs of the
/// same film produce the same bytes (C3).
fn canvas(w: u32, h: u32) -> (u32, u32) {
    ((w & !1).max(2), (h & !1).max(2))
}

/// Put a frame back onto the output canvas, preserving what it shows.
///
/// This is the finish for a motion that *reframes* — a crop window or a
/// rotation. The window is fitted to the canvas and centred, so a small crop
/// becomes a large crop: a 640x360 window on a 1920x1080 canvas plays back
/// three times life size, which is the digital push-in the IR documents it as.
/// Aspect is preserved rather than matched to the canvas, so a window whose
/// aspect differs from the film's is letterboxed instead of having picture the
/// author explicitly asked for trimmed away.
fn fit_to_frame(w: u32, h: u32) -> String {
    format!(
        "scale={w}:{h}:force_original_aspect_ratio=decrease,\
         pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=black,setsar=1,format=yuv420p"
    )
}

/// Put a *scaled* frame back onto the output canvas at exactly `w` x `h`.
///
/// `sw` x `sh` is the scaled size, rounded here with the same rule ffmpeg uses,
/// so the choice below is made from the sizes ffmpeg will really produce. Each
/// arm is safe on its own — a `pad` on a frame that is too large fails with
/// "Invalid too big", which is the failure this whole function exists to keep
/// out of the render.
///
/// The interesting arm is the first, and choosing it is what makes a zoom
/// visible at all. A uniform zoom does not change the aspect ratio, so
/// refitting its result with `force_original_aspect_ratio` is the identity and
/// undoes the zoom exactly. Measured on a bar pattern, 1.0 -> 1.5: refitting
/// put the bars back at x=80 and x=240, the untransformed positions, leaving
/// only resampling blur as evidence that anything happened. Cropping the
/// overflow instead moved them to 140 and 340 — spacing 160 -> 200, exactly
/// 1.25x. So a push-in crops, and only a pull-back pads: when the frame is
/// smaller than the canvas there is no picture outside it to reveal, and
/// centring it on black is the honest result rather than a silent magnification
/// of the wrong thing.
fn fit_scaled_to_canvas(w: u32, h: u32, sw: u32, sh: u32) -> String {
    // One definition, shared with the expression lowering. The interesting arm is
    // the first, and choosing it is what makes a zoom visible at all. A uniform
    // zoom does not change the aspect ratio, so refitting its result with
    // `force_original_aspect_ratio` is the identity and undoes the zoom exactly.
    // Measured on a bar pattern, 1.0 -> 1.5: refitting put the bars back at x=80
    // and x=240, the untransformed positions, leaving only resampling blur as
    // evidence that anything happened. Cropping the overflow instead moved them
    // to 140 and 340 — spacing 160 -> 200, exactly 1.25x. So a push-in crops,
    // and only a pull-back pads: when the frame is smaller than the canvas there
    // is no picture outside it to reveal, and centring it on black is the honest
    // result rather than a silent magnification of the wrong thing.
    Finish::of_scaled(w, h, sw, sh).chain(w, h)
}

/// The `Motion` filter a clip carries, if any.
fn motion_of(clip: &Clip) -> Option<&film_ir::Motion> {
    clip.filters.iter().find_map(|f| match f {
        Filter::Motion(m) => Some(m),
        _ => None,
    })
}

/// A crop dimension, even-ized the way `crop` needs it for 4:2:0.
///
/// `yuv420p` carries chroma at half resolution, so an odd crop dimension is
/// rejected downstream. Rounding here rather than letting the encoder refuse the
/// stream keeps the failure at plan time.
fn even_pixel(v: f64) -> u32 {
    ((v.round() as i64).max(2) & !1) as u32
}

/// The filter shape one frame of an animated clip is rendered through.
///
/// A single source of truth for the per-frame lowering, the run boundaries, and
/// the expression text. When these three disagree the picture stops being the
/// one the IR describes, and there is nothing in a frame count to notice it.
fn shape_at(clip: &Clip, frame: Frame, w: u32, h: u32) -> ChainShape {
    let Some(motion) = motion_of(clip) else {
        return ChainShape { finish: Finish::Fit, scale_on: false, rotate_on: false };
    };
    let mut base = (w, h);
    if let Some(cc) = &motion.crop {
        base = (
            even_pixel(cc.w.evaluate(frame)),
            even_pixel(cc.h.evaluate(frame)),
        );
    }
    let mut finish = Finish::Fit;
    let mut scale_on = false;
    if let Some(sc) = &motion.scale {
        let s = sc.evaluate(frame);
        // A scale of exactly 1.0, or a non-positive one, emits no filter at all
        // rather than a redundant one, and that flips the finish with it.
        if (s - 1.0).abs() > 1e-9 && s > 0.0 {
            scale_on = true;
            finish = Finish::of_scaled(
                w,
                h,
                (base.0 as f64 * s).round().max(0.0) as u32,
                (base.1 as f64 * s).round().max(0.0) as u32,
            );
        }
    }
    // A rotation re-grows the frame, so the fit goes last whatever the scale did.
    let rotate_on = motion
        .rotate
        .as_ref()
        .is_some_and(|rc| rc.evaluate(frame).abs() > 1e-9);
    if rotate_on {
        finish = Finish::Fit;
    }
    ChainShape { finish, scale_on, rotate_on }
}

/// Cut an animated clip where its *filter shape* changes, not where its value
/// changes.
///
/// This is the whole memory argument. Cutting on value changes costs one chain
/// per frame for any continuously varying curve; cutting on shape changes costs
/// one chain per *run* of frames that render through the same filters, and a
/// monotone zoom is two runs whatever its length. Peak memory is then a function
/// of the keyframe count, not of the frame count.
fn motion_runs(clip: &Clip, w: u32, h: u32, length: Frame) -> (Vec<crate::animate::Span>, Vec<ChainShape>) {
    let mut spans = Vec::new();
    let mut shapes = Vec::new();
    let mut start = 0i64;
    let mut cur = shape_at(clip, Frame(0), w, h);
    for f in 1..length.0 {
        let next = shape_at(clip, Frame(f), w, h);
        if next != cur {
            spans.push(run_span(start, f));
            shapes.push(cur);
            start = f;
            cur = next;
        }
    }
    spans.push(run_span(start, length.0));
    shapes.push(cur);
    (spans, shapes)
}

fn run_span(start: i64, end: i64) -> crate::animate::Span {
    crate::animate::Span {
        start: Frame(start),
        end: Frame(end),
        // The expression path reads values out of the curves, not out of the
        // samples, so these are never consulted. Filled rather than left empty
        // because `Span::is_constant` indexes element zero.
        samples: vec![0.0; (end - start).max(0) as usize],
    }
}

/// Whether every span of an animated clip can be cut from one shared head
/// instead of each carrying its own copy of the canvas normalisation.
///
/// An animated clip is lowered to one chain per span, and each of those chains
/// used to normalise the source onto the canvas itself: a full-frame resample
/// of every frame the clip contains, once per span. The normalisation is
/// frame-local and every span of a clip reads the same source frames, so it is
/// the same picture over and over. On the 4422-frame contest film that was
/// 4932 of them across 10079 chains and 2.06 MB of graph, and the render did
/// not finish in twenty minutes. One head per clip computes it once and the
/// spans only cut their own window out of it.
///
/// The gate is deliberately narrow, because sharing the head moves the spans'
/// cut from a source timestamp onto a frame index of the normalised stream, and
/// that is the same window only when:
///
/// - there is more than one span, or there is nothing to share;
/// - the asset's own rate equals the film's, so `fps` is the identity and
///   frame *n* of the head is source frame *n* of the clip;
/// - the rate is exactly 1.0 and no `speed_curve`, so every span wanted the
///   same `setpts` and the head may apply it once.
///
/// Anything else keeps the per-span chains, which are already correct for it.
/// An animated clip at a different rate is not optimised, only left alone.
fn shares_one_normalisation(clip: &Clip, plan: &MotionPlan, film_fps: Fps, asset_fps: Fps) -> bool {
    plan.spans.len() > 1
        && clip.speed_curve.is_none()
        && (clip.effective_speed() - 1.0).abs() < 1e-9
        && asset_fps == film_fps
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
///
/// Every branch ends by putting the span back on the canvas, because `concat`
/// compares width, height *and* SAR across its inputs and refuses the join if
/// any of them differ. `scale` alone also drifts the SAR, because it preserves
/// display aspect and the rounded size is not an exact multiple: measured,
/// `scale=iw*1.010417` then `crop=1280:720` came out 1280x720 at SAR
/// 11632:11637, where the unzoomed span was 1:1. Hence the explicit `setsar=1`
/// in every finish.
fn motion_expression(
    clip: &Clip,
    span: &crate::animate::Span,
    out_w: u32,
    out_h: u32,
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
    let (w, h) = canvas(out_w, out_h);

    let mut pieces: Vec<String> = Vec::new();
    // What the `scale` below will hand on, if there is one: the same rounding
    // ffmpeg does, so the finish is chosen from the sizes ffmpeg will really
    // produce rather than from the float.
    let mut scaled: Option<(u32, u32)> = None;
    let mut rotated = false;
    // What a `scale` is about to see. A crop in the same motion filter has
    // already resized the frame by then, and `scale` is relative to what it
    // sees.
    let mut base_w = w;
    let mut base_h = h;

    if let Some(cc) = &motion.crop {
        let cw = constant_at(&cc.w, clip, span, "crop.w")?;
        let ch = constant_at(&cc.h, clip, span, "crop.h")?;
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
        let cw = (cw.round() as i64).max(2) & !1;
        let ch = (ch.round() as i64).max(2) & !1;
        pieces.push(format!(
            "crop=w={cw}:h={ch}:x='{}':y='{}'",
            (x.round() as i64).max(0),
            (y.round() as i64).max(0)
        ));
        base_w = cw as u32;
        base_h = ch as u32;
    }

    if let Some(sc) = &motion.scale {
        let s = constant_at(sc, clip, span, "scale")?;
        if (s - 1.0).abs() > 1e-9 && s > 0.0 {
            pieces.push(format!("scale=iw*{s:.6}:ih*{s:.6}"));
            scaled = Some((
                (base_w as f64 * s).round().max(0.0) as u32,
                (base_h as f64 * s).round().max(0.0) as u32,
            ));
        }
    }
    if let Some(rc) = &motion.rotate {
        let deg = constant_at(rc, clip, span, "rotate")?;
        if deg.abs() > 1e-9 {
            pieces.push(format!("rotate='{deg:.6}*PI/180':ow=rotw(iw):oh=roth(ih)"));
            rotated = true;
        }
    }

    if pieces.is_empty() {
        return Ok(None);
    }

    // The fit goes last, always. Putting it anywhere but the end is the same
    // defect one filter later: a `rotate` after the fit re-grows the frame and
    // the join fails again, measured at 959x1301 against a 1280x720 canvas.
    if rotated {
        // `rotw`/`roth` is not predictable to the pixel from the curve, and the
        // aspect-preserving fit accepts any input size, so a rotation always
        // finishes that way.
        pieces.push(fit_to_frame(w, h));
    } else if let Some((sw, sh)) = scaled {
        pieces.push(fit_scaled_to_canvas(w, h, sw, sh));
    } else {
        pieces.push(fit_to_frame(w, h));
    }
    Ok(Some(pieces.join(",")))
}

/// A crop dimension: round half up, then keep it even, then never go below 2.
///
/// The same value the per-frame path computes in Rust as
/// `(x.round() as i64).max(2) & !1`, spelled so ffmpeg's evaluator produces it.
/// `floor(x + 0.5)` is round-half-up and `x` is non-negative for any real crop
/// size, so this agrees with `f64::round` on the whole domain that matters.
fn even_pixel_expr(raw: &str) -> String {
    format!("max(2,2*floor(floor(({raw})+0.5)/2))")
}

/// A crop offset: round half up, never negative.
fn nonneg_pixel_expr(raw: &str) -> String {
    format!("max(0,floor(({raw})+0.5))")
}

/// A scale or rotation factor, rounded to six decimals inside the evaluator.
///
/// The per-frame path rounds in Rust and emits `{:.6}`; the literal ffmpeg
/// parses is therefore the nearest double to a six-decimal number. Without this
/// wrapper the expression would hand ffmpeg the full-precision value, and
/// `1920 * S` would occasionally land on the other side of an integer from
/// `1920 * round6(S)` — one pixel, on one frame, with nothing to report it.
fn six_dp_expr(raw: &str) -> String {
    format!("floor(({raw})*1000000+0.5)/1000000")
}

/// One property of a clip, as ffmpeg will read it across a whole run.
///
/// Returns the expression and whether it varies. The flag matters: a constant
/// needs no `eval=frame`, and leaving it off keeps the emitted text identical to
/// what the per-frame path produced for a clip whose curve never moves.
fn run_expr(clip: &Clip, curve: &film_ir::Curve, span: &crate::animate::Span) -> Result<(String, bool), RenderError> {
    let local = crate::animate::localize(curve, clip);
    let rebased = crate::animate::rebase(&local, span.start);
    match crate::animate::expression(&rebased, "n", Frame(span.len() as i64)) {
        Some(crate::animate::Expr::Varying(s)) => Ok((s, true)),
        Some(crate::animate::Expr::Constant(v)) => Ok((crate::animate::literal(v), false)),
        // `motion_plan` checked every curve before choosing this lowering, so
        // reaching here means the decision and the emitter disagree. A wrong
        // picture is the worst outcome available, and a render error says which
        // clip is at fault.
        None => Err(RenderError::Unimplemented(format!(
            "clip `{}`: the animated property could not be expressed for frames {}..{}",
            clip.id, span.start.0, span.end.0
        ))),
    }
}

/// The transform for one run, as per-frame expressions.
///
/// The chain is the same one the per-frame path builds — crop, then scale, then
/// rotate, then the fit — with each animated number replaced by an expression
/// over `n` and the filters that do not apply on any frame of this run left out.
/// A run shares one [`ChainShape`] precisely so that the filter *set* is
/// constant across it; without that, a `scale` that passes through exactly 1.0
/// would need the filter to appear and disappear mid-chain, which no filtergraph
/// can express.
///
/// Every expression is quoted. They are full of commas, and an unquoted comma is
/// a filter separator, so `crop=w='...'`, not `crop=w=...` — an unquoted
/// expression here does not fail at this filter but turns the rest of the
/// graph into nonsense.
fn motion_chain_expr(
    clip: &Clip,
    plan: &MotionPlan,
    si: usize,
    out_w: u32,
    out_h: u32,
) -> Result<Option<String>, RenderError> {
    let Some(motion) = motion_of(clip) else { return Ok(None) };
    let (w, h) = canvas(out_w, out_h);
    let span = &plan.spans[si];
    let shape = plan.shapes[si];
    let mut pieces: Vec<String> = Vec::new();

    if let Some(cc) = &motion.crop {
        let (cw, _) = run_expr(clip, &cc.w, span)?;
        let (ch, _) = run_expr(clip, &cc.h, span)?;
        let (x, _) = match &cc.x {
            Some(c) => run_expr(clip, c, span)?,
            None => (crate::animate::literal(0.0), false),
        };
        let (y, _) = match &cc.y {
            Some(c) => run_expr(clip, c, span)?,
            None => (crate::animate::literal(0.0), false),
        };
        pieces.push(format!(
            "crop=w='{}':h='{}':x='{}':y='{}'",
            even_pixel_expr(&cw),
            even_pixel_expr(&ch),
            nonneg_pixel_expr(&x),
            nonneg_pixel_expr(&y)
        ));
    }

    if shape.scale_on {
        let Some(sc) = &motion.scale else { return Ok(None) };
        let (s, varies) = run_expr(clip, sc, span)?;
        let s = six_dp_expr(&s);
        // `eval=frame` is what turns `w` and `h` into per-frame quantities. Left
        // off for a constant so an unmoving clip compiles to the same text it
        // always did.
        let eval = if varies { ":eval=frame" } else { "" };
        pieces.push(format!("scale=w='iw*{s}':h='ih*{s}'{eval}"));
    }

    if shape.rotate_on {
        let Some(rc) = &motion.rotate else { return Ok(None) };
        let (d, _) = run_expr(clip, rc, span)?;
        pieces.push(format!(
            "rotate='({})*PI/180':ow=rotw(iw):oh=roth(ih)",
            six_dp_expr(&d)
        ));
    }

    if pieces.is_empty() {
        return Ok(None);
    }
    // The fit goes last, always. Anything placed after it re-grows the frame and
    // undoes it — the same defect one filter later.
    pieces.push(shape.finish.chain(w, h));
    if shape.finish != Finish::Fit {
        // `Finish::Fit` ends in `format=yuv420p` and the other two do not, which
        // is fine in the per-frame path because a multi-span clip is always
        // `split`, and the explicit pin there stops the fan-out from changing
        // the negotiated format. An expression chain can be a single chain, so
        // it has to say the format itself: left to negotiation, this clip and
        // the static clip it joins can come out of `concat` in different pixel
        // formats, and swscale does not put the luma on the same phase for
        // both. A passthrough on the frames the finish already produced.
        pieces.push("format=yuv420p".to_string());
    }
    Ok(Some(pieces.join(",")))
}

/// The transform for one span or run, dispatched on the lowering in force.
fn motion_chain(
    clip: &Clip,
    plan: &MotionPlan,
    si: usize,
    out_w: u32,
    out_h: u32,
) -> Result<Option<String>, RenderError> {
    match plan.lowering {
        Lowering::Constant => motion_expression(clip, &plan.spans[si], out_w, out_h),
        Lowering::Expression => motion_chain_expr(clip, plan, si, out_w, out_h),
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

/// The `-i` index for an asset, adding the input the first time it is asked for.
///
/// Two clips that name one asset share one `-i`: ffmpeg splits the stream
/// itself when two chains read the same label, so a second request is free and
/// a second input would only buy a second decode of the same file. Video clips
/// and sound-only clips go through here alike, which is what lets a music bed
/// reuse the very input the picture was cut from.
#[allow(clippy::too_many_arguments)]
fn resolve_input(
    asset: &Asset,
    root: &Path,
    inputs: &mut Vec<PathBuf>,
    input_args: &mut Vec<Vec<String>>,
    input_of: &mut Vec<(String, usize)>,
) -> usize {
    if let Some(k) = input_index(input_of, &asset.id) {
        return k;
    }
    let p = Path::new(&asset.path);
    let full = if p.is_absolute() {
        p.to_path_buf()
    } else {
        root.join(p)
    };
    let k = inputs.len();
    let (args, resolved) = crate::sequence_input::input_prefix(asset, &full, root);
    input_args.push(args);
    inputs.push(resolved);
    input_of.push((asset.id.clone(), k));
    k
}

fn build(film: &Film, root: &Path, workdir: &Path) -> Result<Built, RenderError> {
    build_pass(film, root, workdir, None, "", 0.0)
}

/// How much of the previous pass's tail this pass takes back as its own.
///
/// A dissolve consumes overlap between two clips, so a pair of 240-frame clips
/// joined by a 24-frame dissolve plays 456 frames (SPEC C8). Split the render
/// between them and the overlap is on both sides of the join: the earlier pass
/// rendered it and the later one renders it again, and the film comes out long
/// by d frames per boundary. Measured before this was settled: `two.film` gave
/// **180 frames split against 168** in one process, and a 43-pass render of the
/// 43-clip contest film gave 4932 against a true 4398 — 534 frames of overlap,
/// one boundary at a time, exit code 0, playable file. The failure SPEC §4.7
/// names, introduced by the split rather than by ffmpeg.
///
/// The earlier pass therefore gives those d frames up, and this pass hands them
/// back as a plain join. What that costs is stated where it happens rather than
/// absorbed: the dissolve at a pass boundary plays as a cut. The frame count and
/// every downstream clock — captions, sound beds, the xfade offsets — are exact;
/// only the pixels across the join differ, and only at a join the render already
/// warns about.
fn tail_given_up(ordered: &[&Clip], hi: usize, fps: Fps) -> f64 {
    let Some(next) = ordered.get(hi) else {
        return 0.0;
    };
    let Some(t) = next.transition_in.as_ref() else {
        return 0.0;
    };
    let secs = fps.frames_to_seconds(t.frames().0);
    if secs > 0.0 && !matches!(t, Transition::Cut) {
        secs
    } else {
        0.0
    }
}

/// Compile the graph for one pass.
///
/// `clips` is `None` for the whole film — what `plan` and `--plan-only` show, and
/// what an agent audits. It is `Some` for a render pass: a contiguous run of the
/// video track rendered by its own ffmpeg process so that no single graph exceeds
/// the chain budget. A pass is rendered end to end and joined without
/// re-encoding, so the edit is unchanged — only how many processes carry it.
///
/// `tag` names this pass's scratch files, so a multi-pass render does not have
/// three passes pointing at one another's filtergraph.
///
/// `tail_trim` is seconds to give up from the last clip, which is
/// [`tail_given_up`]'s answer for this range. Zero for a whole film.
fn build_pass(
    film: &Film,
    root: &Path,
    workdir: &Path,
    clips: Option<&[&Clip]>,
    tag: &str,
    tail_trim: f64,
) -> Result<Built, RenderError> {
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

    let clips: Vec<&Clip> = match clips {
        Some(subset) => subset.to_vec(),
        None => {
            let mut all: Vec<&Clip> = video_track.clips.iter().collect();
            all.sort_by_key(|c| c.at.0);
            all
        }
    };
    if clips.is_empty() {
        return Err(RenderError::NoVideoTrack);
    }

    // Which window of the programme this pass covers, and the suffix its
    // scratch files carry. A single pass is the whole film and keeps the
    // unadorned names, so `plan --plan-only` and every existing render are
    // untouched.
    let pass_start = clips[0].at;
    let pass_end = clips
        .last()
        .map(|c| Frame(c.at.0 + c.source_frames().0))
        .unwrap_or(pass_start);
    // Whether this pass *is* the whole programme. It decides whether sound beds
    // are cut to the pass window, and it has to: a bed that begins after the
    // picture ends has always been mixed in, delayed past the last frame, and
    // dropping it would change every film that has one. Only a genuine split
    // makes the window a real boundary, and only there does a bed that started
    // in an earlier pass have to be cut over rather than repeated.
    let whole_programme = {
        let mut all: Vec<&Clip> = film
            .tracks
            .iter()
            .filter(|t| t.kind == TrackKind::Video && !t.muted)
            .flat_map(|t| t.clips.iter())
            .collect();
        all.sort_by_key(|c| c.at.0);
        let start = all.first().map(|c| c.at).unwrap_or(pass_start);
        let end = all
            .last()
            .map(|c| Frame(c.at.0 + c.source_frames().0))
            .unwrap_or(pass_end);
        pass_start <= start && pass_end >= end
    };

    let film_fps: Fps = film.output.fps;
    let (w, h) = (film.output.width, film.output.height);
    let fps_str = film_fps.to_string();

    // ---- resolve every clip into a segment
    let mut segments: Vec<Segment> = Vec::new();
    let last = clips.len() - 1;
    for (i, clip) in clips.iter().enumerate() {
        let asset = film
            .asset(&clip.asset)
            .ok_or_else(|| RenderError::UnknownAsset(clip.asset.clone()))?;
        let input = resolve_input(asset, root, &mut inputs, &mut input_args, &mut input_of);

        let src_in_frame = clip.src_in;
        let mut src_out_frame = clip.src_out;
        if i == last && tail_trim > 0.0 {
            // Hand the dissolve's overlap to the next pass. The cut is made in
            // *source* frames, because that is where a trim happens, and the
            // amount is scaled by the rate: `tail_trim` seconds of programme is
            // `tail_trim * speed` seconds of source, so a clip running at 2x
            // gives up twice as many source frames as it shows timeline frames.
            // One rounding, on a whole frame, done here rather than spread across
            // the seconds conversion that follows (SPEC C1).
            let rate = clip.effective_speed();
            let asset_fps = asset.media.fps;
            let source_frames = (tail_trim * rate * asset_fps.num as f64 / asset_fps.den as f64)
                .round()
                .max(0.0) as i64;
            let available = (src_out_frame.0 - src_in_frame.0).max(0);
            src_out_frame = Frame(src_out_frame.0 - source_frames.min(available));
        }
        let src_in = asset.media.fps.frames_to_seconds(src_in_frame.0);
        let src_out = asset.media.fps.frames_to_seconds(src_out_frame.0);
        let duration = ((src_out - src_in) / clip.effective_speed()).max(0.0);

        let mut blend = None;
        let mut fade_in = None;
        if let Some(t) = &clip.transition_in {
            let secs = film_fps.frames_to_seconds(t.frames().0);
            // Whether something precedes *this graph*, not whether the clip is
            // first in the film.
            if segments.is_empty() {
                // Nothing precedes this clip *in this graph*. That is two
                // different situations and they must not be reported the same
                // way: at the head of the film there really is no preceding
                // clip, and saying otherwise would send the caller looking for
                // a clip that does not exist. At the head of a *pass* the
                // preceding clip is one range over and its overlap has been
                // given to this pass, so the dissolve plays as a cut — which is
                // a cost the split chose, not a defect in the IR.
                if secs > 0.0 {
                    if whole_programme {
                        warnings.push(format!(
                            "clip `{}` is first on the track; its {} transition has no \
                             preceding clip and was ignored",
                            clip.id,
                            transition_name(t)
                        ));
                    } else {
                        // Not warned about here. `build_passes` knows which pass
                        // every clip opens, so it can say this once with all the
                        // clips in it; saying it per clip produced 27 identical
                        // lines on the 43-clip film, which is noise wearing the
                        // costume of a warning.
                    }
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

        // The asset's own rate. The animation lowering is chosen against it:
        // `fps=` between the trim and the transform must be the identity for a
        // chain's frame index to still name the source frame the curve is
        // written against.
        let asset_fps = asset.media.fps;

        segments.push(Segment {
            clip_id: clip.id.clone(),
            intent: clip.intent.clone(),
            input,
            src_in,
            src_out,
            src_in_frame,
            src_out_frame,
            has_audio: asset.media.has_audio.unwrap_or(false),
            duration,
            speed: clip.effective_speed(),
            blend,
            fade_in,
            filters: clip.filters.clone(),
            motion: motion_plan(clip, film_fps, asset_fps, w, h, fade_in.is_some()),
        });
    }

    // Every sound-only chain ends here, so the noise floor, the rate and the
    // channel layout are the same whatever produced the samples. `amix` needs
    // its inputs to agree on all three, and `adelay` needs 48kHz for a
    // millisecond to be exactly 48 samples. Declared out here rather than
    // inside the per-segment loop because the audio tracks build the same tail.
    let audio_tail = format!(
        "aresample=48000:async=1,\
         aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo"
    );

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
        // The shared picture tail. The rate scale lives in `speed_chain`, which
        // is per-span for an animated clip, so the tail is built inside the
        // loop rather than hoisted. `speed_chain` already ends in a separator.
        let picture_tail = |rate: f64| {
            let (w, h) = canvas(w, h);
            format!("{}fps={fps_str},{}", speed_chain(rate), fit_to_frame(w, h))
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
            // ---- animated clip: one normalised head, then one window per span.
            //
            // Each span cuts between two integer frames, which measured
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
            // Where the normalisation is allowed to live. See
            // `shares_one_normalisation` for why the gate is this narrow.
            let shared = match plan.lowering {
                // The expression path's own gates already require every
                // condition `shares_one_normalisation` tests — no speed curve,
                // rate 1.0, the asset's rate equal to the film's — and it wants
                // the head shared for the same reason: every run of a clip
                // reads the same normalised frames, and normalising them once
                // is the difference between one resample per frame and one per
                // clip.
                Lowering::Expression => plan.spans.len() > 1,
                Lowering::Constant => {
                    shares_one_normalisation(clips[i], plan, film_fps, asset_fps)
                }
            };
            let mut vlabels: Vec<String> = Vec::new();
            let mut alabels: Vec<String> = Vec::new();
            if shared {
                // The head is the plain clip's own chain — trim, rate, canvas
                // fit, and the clip's static filters — so what the spans read is
                // the same picture the static path produces, computed once for
                // the whole clip instead of once per span.
                let mut head = format!(
                    "[{k}:v]trim=start={:.6}:end={:.6},{}",
                    seg.src_in, seg.src_out, picture_tail(seg.speed)
                );
                for c in &static_video {
                    head.push(',');
                    head.push_str(c);
                }
                let hub = format!("mvh{i}");
                head.push_str(&format!("[{hub}]"));
                parts.push(head);
                let fan: String = (0..plan.spans.len())
                    .map(|si| format!("[mvp{i}_{si}]"))
                    .collect();
                parts.push(format!(
                    "[{hub}]split=outputs={}{fan}",
                    plan.spans.len()
                ));
            }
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
                let mut chain = if shared {
                    // The head already trimmed the clip and counted it in the
                    // film's rate, so frame `span.start` of its output is source
                    // frame `span.start` of the clip. Cutting on the index
                    // rather than on a timestamp is what makes this immune to
                    // the six-decimal rounding the timestamp form needs — the
                    // windows are now exactly the spans `union_spans` cut, with
                    // no frame doubled and none dropped.
                    format!(
                        "[mvp{i}_{si}]trim=start_frame={}:end_frame={},setpts=PTS-STARTPTS",
                        span.start.0, span.end.0
                    )
                } else {
                    let mut c = format!(
                        "[{k}:v]trim=start={a:.6}:end={b:.6},{}",
                        picture_tail(span_speed)
                    );
                    for f in &static_video {
                        c.push(',');
                        c.push_str(f);
                    }
                    c
                };
                if let Some(expr) = motion_chain(clips[i], plan, si, w, h)? {
                    // `motion_chain` ends every branch by putting the span back
                    // on the output canvas, so all of them — and every other
                    // clip in the film — enter `concat` with the same width,
                    // height and SAR. See `Finish`.
                    chain.push(',');
                    chain.push_str(&expr);
                }
                if let Some(d) = seg.fade_in {
                    chain.push_str(&format!(",fade=t=in:st=0:d={d:.6}:color=black"));
                }
                if shared && !chain.ends_with("format=yuv420p") {
                    // Pin the pixel format rather than let ffmpeg negotiate it.
                    // Adding the `split` changes what ffmpeg picks: measured on
                    // the bar pattern, the same spans came out of a fan-out as
                    // yuv444p where the per-span chains gave yuv420p, and
                    // swscale does not put the luma on the same phase for both
                    // — 50 of 156 frames moved by up to 181, with the bar period
                    // unchanged. Declaring the format makes a span's output the
                    // same whatever the fan-out above it looks like, and it is a
                    // passthrough on the frames the chain already produced.
                    chain.push_str(",format=yuv420p");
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
        // `xfade` refuses a pair whose two inputs disagree about the timebase,
        // and the two ways a clip reaches this stage disagree by construction:
        // a plain clip hands on what `fps` produced -- the film's own rate --
        // while an animated clip rejoins its lowered spans with `concat`, whose
        // output timebase is AVTB. So any film that mixes the two and
        // dissolves between them fails to configure:
        //
        //     First input link main timebase (1/1000000) do not match the
        //     corresponding second input link xfade timebase (1/24)
        //
        // The error names whichever side is the concat, so settling one of the
        // two, or only the first transition, fixes nothing: every input of
        // every `xfade` is settled, the accumulator included, because after a
        // hard cut that is a `concat` output and after a dissolve it is the
        // previous `xfade`'s.
        //
        // `settb` changes the clock a filter reads and nothing else. Measured
        // on a bar pattern, settling a pair that already agreed produced
        // byte-identical output.
        //
        // The audio side needs no such thing and deliberately gets none:
        // `acrossfade` was measured against the same mixed pair -- a concat
        // output at AVTB against a single chain at 1/48000, and the same mix
        // three deep -- and it accepts them, decoding to bit-identical samples
        // either way. An `asettb` here would be a guess about a filter that
        // has already been shown to cope.
        let tb = frame_timebase(film_fps);
        for i in 1..n {
            let (nv, na) = (format!("vx{i}"), format!("ax{i}"));
            match &segments[i].blend {
                Some((kind, d)) => {
                    let offset = (acc - d).max(0.0);
                    let (ta, tb_in) = (format!("vt{i}a"), format!("vt{i}b"));
                    parts.push(format!("[{vc}]settb={tb}[{ta}]"));
                    parts.push(format!("[v{i}]settb={tb}[{tb_in}]"));
                    parts.push(format!(
                        "[{ta}][{tb_in}]xfade=transition={kind}:duration={d:.6}:offset={offset:.6}[{nv}]"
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

    // ---- sound-only tracks, mixed under the programme's own audio
    //
    // A film may carry narration or a music bed on a `TrackKind::Audio` track.
    // Until now those clips never reached the graph at all: the IR took them,
    // `validate` even checks the asset really has sound (E018), and the render
    // came out with the track simply missing. A field that enters the IR and
    // has no effect on the delivered file is SPEC C2 violated -- the IR is the
    // contract, and a silent omission is not a contract.
    //
    // Each clip is trimmed to its own source range, rate-corrected, filtered,
    // conformed, and then delayed onto the timeline by its `at`. The delay is
    // the whole placement mechanism: the picture track is `concat`ned
    // end-to-end, so a clip's `at` has to become an offset in the mix rather
    // than a join. `adelay=delays=..:all=1` shifts every channel of a stereo
    // pair, where the older `adelay=..|..` spelling has to be told the channel
    // count and silently does nothing useful when it is wrong.
    //
    // `amix` then sums the beds with the programme's own audio. It does not
    // average them — see the `normalize=0` below, which is not a default worth
    // changing lightly.
    let mut audio_clips: Vec<&Clip> = film
        .tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Audio && !t.muted)
        .flat_map(|t| t.clips.iter())
        .collect();
    // The picture is `concat`ned, so a pass starts at its first video clip's
    // `at`, not at frame 0. Ordering the beds by `at` and taking the difference
    // from `pass_start` is what keeps a bed that shares a position with the
    // opening picture at the head of the mix rather than a gap early.
    audio_clips.sort_by_key(|c| c.at.0);
    let mut mix_labels: Vec<String> = Vec::new();

    for (n, ac) in audio_clips.iter().enumerate() {
        let asset = film
            .asset(&ac.asset)
            .ok_or_else(|| RenderError::UnknownAsset(ac.asset.clone()))?;
        if ac.speed_curve.is_some() {
            // The picture path lowers an animated rate into one span per
            // keyframe. Sound has no such lowering, and reading the curve's
            // mean instead would place the clip at the wrong length while
            // reporting success -- so say so rather than guess.
            return Err(RenderError::Unimplemented(format!(
                "audio clip `{}` carries a `speed_curve`; animated speed is \
                 implemented for picture clips only",
                ac.id
            )));
        }
        let speed = ac.effective_speed();
        // How long the bed occupies the programme, in film frames. Used to
        // decide which pass owns it.
        let bed_len = ((ac.source_frames().0 as f64 / speed).round() as i64).max(0);

        // A bed belongs to exactly one pass. One that finished before this pass
        // is not repeated, and one that has not started yet is not heard early.
        // Skipped only when the film is split: a whole-programme pass keeps every
        // bed it has always had, including one that lands past the last frame.
        if !whole_programme && (ac.at.0 + bed_len <= pass_start.0 || ac.at.0 >= pass_end.0) {
            continue;
        }

        let k = resolve_input(asset, root, &mut inputs, &mut input_args, &mut input_of);
        let mut src_in_frame = ac.src_in;
        let mut at = ac.at;
        if at < pass_start {
            // The bed began in an earlier pass, so this pass carries its tail.
            // The source has to be cut to the same point, or the part already
            // heard in the previous pass is played a second time — audible as a
            // doubled narration line, and a gate cannot see it.
            let elapsed = pass_start.0 - at.0;
            src_in_frame = Frame(
                src_in_frame.0 + (elapsed as f64 * speed).round() as i64,
            );
            at = pass_start;
        }
        let src_in = asset.media.fps.frames_to_seconds(src_in_frame.0);
        let src_out = asset.media.fps.frames_to_seconds(ac.src_out.0);
        let duration = ((src_out - src_in) / speed).max(0.0);

        if let Some(t) = &ac.transition_in {
            let secs = film_fps.frames_to_seconds(t.frames().0);
            if secs > 0.0 {
                warnings.push(format!(
                    "audio clip `{}` declares a {} transition; a bed has no \
                     preceding bed to blend from, so it was ignored",
                    ac.id,
                    transition_name(t)
                ));
            }
        }

        let mut chain = format!(
            "[{k}:a]atrim=start={src_in:.6}:end={src_out:.6},asetpts=PTS-STARTPTS,{},{audio_tail}",
            atempo_chain(speed)
        );
        for f in &ac.filters {
            if let Some(c) = audio_filter(f, duration) {
                chain.push(',');
                chain.push_str(&c);
            }
        }
        // Last, after the resample: at 48kHz a millisecond is exactly 48
        // samples, so the delay lands where the IR put the clip. Ahead of it,
        // the same number of milliseconds is a different number of samples and
        // the offset drifts with the source rate.
        // `at` is the bed's first frame *inside this pass*, which is its own
        // first frame unless it was carried over from an earlier pass — in which
        // case the source was cut to match and the delay is zero by
        // construction. A bed beginning before the pass is an ordinary
        // consequence of splitting the render, not a mistake in the IR, so it
        // says nothing here.
        let delay = delay_millis(at.0 - pass_start.0, film_fps);
        let label = format!("ab{n}");
        chain.push_str(&format!(",adelay=delays={delay}:all=1[{label}]"));
        parts.push(chain);
        mix_labels.push(label);
    }

    // Gated on the beds actually emitted rather than on a track being present:
    // an empty track must leave the graph exactly as it was, or every existing
    // render would change bytes for a film that says nothing about sound.
    //
    // `normalize=0` is not a style choice, it is the fix for a defect that is
    // invisible until someone listens to the result. By default `amix` divides
    // every input by the number of inputs that are *currently active*, and
    // `adelay` guarantees that count is not constant: a bed becomes active at
    // its own `at` and stops when its own content runs out. Across a programme
    // the active count falls from "every bed" to "whichever one is speaking",
    // so each surviving bed is divided by a smaller and smaller number and
    // gets steadily louder.
    //
    // Measured on a 258s film with 19 beds over a silent picture: the default
    // climbed 37.9 dB from the first narration to the last, and 1.6 dB with
    // `normalize=0`. The 19 source files were flat to 0.5 dB, so none of the
    // climb was the material. `loudnorm` was not the cause -- with the mix
    // fixed, single-pass normalisation measured flat, and a second
    // measurement pass changed the end-to-end figure by 0.2 dB.
    //
    // Summing rather than averaging is also the honest reading of a mix: two
    // beds that genuinely overlap should add, and the `loudnorm` below is
    // what holds the result under the true-peak target.
    if !mix_labels.is_empty() {
        let refs = std::iter::once(format!("[{acur}]"))
            .chain(mix_labels.iter().map(|l| format!("[{l}]")))
            .collect::<Vec<_>>()
            .join("");
        parts.push(format!(
            "{refs}amix=inputs={}:duration=longest:dropout_transition=0:normalize=0[amixed]",
            mix_labels.len() + 1
        ));
        acur = "amixed".to_string();
    }

    // ---- captions, burned in via ASS
    //
    // A pass sees its own window of the programme, so the captions are cut to it
    // and their times are shifted to be relative to the pass. The shift is
    // applied to *frames*, before the centisecond conversion in `write_ass`, so
    // a caption in the second pass is rounded to centiseconds once rather than
    // rounded, then shifted, and rounded again. A whole film is one pass, and
    // this filter is the identity for it.
    let caption_clips: Vec<(Frame, Frame, CaptionBody)> = collect_captions(film)
        .into_iter()
        .filter(|(at, len, _)| *at < pass_end && at.0 + len.0 > pass_start.0)
        .map(|(at, len, body)| ((at.0 - pass_start.0).max(0), len, body))
        .map(|(at, len, body)| (Frame(at), len, body))
        .collect();
    let ass = if caption_clips.is_empty() {
        None
    } else {
        let p = write_ass(
            &caption_clips,
            film_fps,
            film.output.width,
            film.output.height,
            &workdir.join(format!("captions{tag}.ass")),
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
    //
    // The question is about the whole programme, not about the picture track.
    // A slideshow with a narration bed over it is silent *and* loud at the same
    // time, and asking only about the picture segments is exactly how a
    // narrator's film ends up unnormalised while the filter graph says the
    // target was applied.
    let t = &film.audio;
    let all_silent = segments.iter().all(|s| !s.has_audio) && mix_labels.is_empty();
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

    let filter_complex = parts.join(";");
    let filter_script = write_filter_script(&filter_complex, workdir, tag)?;

    Ok(Built {
        inputs,
        input_args,
        filter_complex,
        filter_script,
        ass,
        total_frames,
        duration_secs,
        segments,
        warnings,
        vout: vcur,
        aout: acur,
    })
}

/// Put the filter graph on disk and hand ffmpeg its path.
///
/// The graph cannot ride on the command line. Animated transforms are lowered
/// to one span per frame (see [`crate::animate`]), so the graph grows with the
/// *frame count* rather than the keyframe count: a 43-clip, 4878-frame film
/// compiles to 88k characters of filtergraph, and `CreateProcess` refuses a
/// command line past 32,767 with nothing more actionable than "the file name
/// or extension is too long" (os error 206). POSIX caps `execve` at 2MB, which
/// is why this only ever showed up on Windows.
///
/// `-/option <file>` is ffmpeg's "take this option's value from a file" form
/// (7.1 and later) and reads the bytes literally, so the graph ffmpeg parses is
/// the graph [`RenderPlan::filter_complex`] holds — measured byte-identical
/// output against the inline form. The older `-filter_complex_script` spelling
/// of the same idea is gone in 9.0, which is the ffmpeg this project targets.
///
/// The name is fixed rather than unique so a repeated plan overwrites its
/// predecessor instead of filling the work directory; the caller still owns
/// the file and removes it when the plan is spent.
fn write_filter_script(graph: &str, workdir: &Path, tag: &str) -> Result<PathBuf, RenderError> {
    let p = workdir.join(format!("filter_complex{tag}.txt"));
    if let Some(parent) = p.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::write(&p, graph)?;
    Ok(p)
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
/// the `subtitles` filter needs it on disk before ffmpeg starts, and always
/// writes the filter graph there for the same reason. Both are scratch files
/// the returned plan owns; call [`RenderPlan::remove_script`] when the command
/// line is no longer going to be run.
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
    args.push("-/filter_complex".into());
    args.push(b.filter_script.display().to_string());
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
        filter_script: b.filter_script,
        ass: b.ass,
        total_frames: b.total_frames,
        duration_secs: b.duration_secs,
        segments: b.segments,
        warnings: b.warnings,
    }
}

/// Memory one ffmpeg process is allowed to aim for.
///
/// ffmpeg opens a frame pool per filter link *when it configures the graph*, so
/// peak memory is a function of the link count and not of the order the graph
/// is joined in. `-filter_threads` / `-threads` at 1 / 2 / 4 move the peak by
/// under 4% (2027 / 2098 / 2032 MB) because the pools are per *link*, not per
/// thread. So the peak is
///
/// ```text
/// peak ≈ 300 MB + 5 MB × chains
/// ```
///
/// **These numbers were measured, and the measurement is the point.** The first
/// fit said 750 MB over 13 MB a chain, taken from a graph shape this crate no
/// longer emits, and it was wrong by 3x: a pass the old arithmetic called 192
/// chains predicted 3246 MB and peaked at 1062. The cause was that the budget
/// was applied to `2 + 2*(spans-1)` per clip — a guess at the graph, not a count
/// of it, and low by about 6x against a pass that really held 1540 chains. A
/// budget derived from a fiction is a budget nobody can argue with, so the count
/// is now taken off the emitted text ([`filter_chains`]) and the constants fitted
/// to that.
///
/// The fit, at 1920x1080 on ffmpeg 9.0.2, sampling the ffmpeg process tree:
///
/// | chains | measured | predicted |
/// |---|---|---|
/// | 197 | 1092 MB | 1285 MB |
/// | 269 | 1319 MB | 1645 MB |
/// | 374 | 2101 MB | 2170 MB |
/// | 1725 | 7813 MB | 8925 MB |
///
/// Two films, same chain count, same peak: `two.film` at 374 chains measured
/// 2101 MB and `sub8.film` at 374 chains measured 2002 MB. 5 MB and 300 MB sit
/// above every measured point rather than through them — under-predicting memory
/// is the direction that gets the machine killed.
///
/// The whole point is that this is a bound and not a slope: bound the chains in
/// any one process and the peak stops depending on the film. 3 GB leaves a long
/// single-take film in one process, because a film that *has* to be split is
/// paying seams at the joins, and a budget loose enough never to split is not a
/// bound. `sub8.film` in one process measured 7813 MB; at this budget it renders
/// in 3.
pub const PEAK_BUDGET_MB: usize = 3072;

/// What a render costs before it starts, in chains.
///
/// Kept as two constants so the budget above reads as a budget rather than a
/// magic number, and so the prediction a warning prints comes from the same
/// arithmetic the partitioning uses.
const PEAK_FLOOR_MB: usize = 300;
const CHAIN_MB: usize = 5;

/// The chain budget, derived from the memory budget.
///
/// `FILM_LANG_PEAK_BUDGET_MB` overrides the ceiling, which is the one knob
/// worth having here: memory and seams trade against each other, the film does
/// not get to say which it prefers, and the warnings that report a split have to
/// be able to hand the caller a way to act on it. It follows `FILM_LANG_FONT`
/// and the other `FILM_LANG_*` overrides in being an environment variable
/// rather than a flag, because it is a property of the machine rendering, not of
/// the edit — the same IR on a bigger machine should not need a different
/// command line. A value of 0 or less means "no ceiling": one process, and
/// whatever the machine can hold.
pub fn chains_per_pass() -> usize {
    if let Ok(v) = std::env::var("FILM_LANG_PEAK_BUDGET_MB") {
        if let Ok(mb) = v.parse::<i64>() {
            return if mb <= 0 {
                usize::MAX
            } else {
                ((mb as usize).saturating_sub(PEAK_FLOOR_MB) / CHAIN_MB).max(1)
            };
        }
    }
    PEAK_BUDGET_MB.saturating_sub(PEAK_FLOOR_MB) / CHAIN_MB
}

/// Peak memory a given chain count is expected to need.
pub fn predicted_peak_mb(chains: usize) -> usize {
    PEAK_FLOOR_MB + chains * CHAIN_MB
}

/// How many filter chains a graph really has.
///
/// **Counted off the emitted text, not predicted from the IR.** The previous
/// version cost a clip `2 + 2*(spans-1)` — two chains per span on each of the
/// video and audio sides — and that number is nothing like the graph the builder
/// writes. A pass the proxy called 264 chains held **1540** filter instances in
/// the file: one head chain, a `split` fanning out to every span, a filter line
/// per span, and a `concat` per join, which is a handful of filters each.
///
/// The budget was being applied to that fiction, which is why it under-counted
/// the graph by roughly 6x, warned on nearly every clip, and split a 43-clip
/// film into 43 passes while the real peak stayed near 1.7 GB.
///
/// Chains are separated by `;`. A `;` inside a quoted option is not a separator,
/// so the scan tracks quoting rather than counting bytes.
fn filter_chains(graph: &str) -> usize {
    let mut count = 0usize;
    let mut quoted = false;
    let mut escaped = false;
    for ch in graph.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if quoted => escaped = true,
            '\'' => quoted = !quoted,
            ';' if !quoted => count += 1,
            _ => {}
        }
    }
    count
}

/// The video clips of the unmuted video track, in programme order.
fn ordered_video_clips<'a>(film: &'a Film) -> Result<Vec<&'a Clip>, RenderError> {
    let track = film
        .tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Video && !t.muted)
        .max_by_key(|t| t.clips.len())
        .ok_or(RenderError::NoVideoTrack)?;
    let mut clips: Vec<&Clip> = track.clips.iter().collect();
    clips.sort_by_key(|c| c.at.0);
    if clips.is_empty() {
        return Err(RenderError::NoVideoTrack);
    }
    Ok(clips)
}

/// A contiguous run of the video track carried by one ffmpeg process.
struct Pass<'a> {
    clips: Vec<&'a Clip>,
    plan: RenderPlan,
    chains: usize,
}

/// What a completed render reports.
///
/// Accumulated across the passes rather than taken from one of them, because
/// there is no one graph any more: the whole film is a sequence of bounded
/// graphs joined without re-encoding.
#[derive(Debug, Clone)]
pub struct RenderReport {
    pub total_frames: Frame,
    pub duration_secs: f64,
    pub segments: Vec<Segment>,
    pub warnings: Vec<String>,
    /// How many ffmpeg processes carried the render. One for a film that fits.
    pub passes: usize,
    /// The largest single graph, in chains. This is what the peak is made of.
    pub max_chains: usize,
    /// The scratch file the first pass left behind, for the caller's cleanup.
    pub filter_script: PathBuf,
}

/// Split the video track so no single graph exceeds the chain budget.
///
/// Halving rather than a greedy sweep, and the reason is that the chain count is
/// only knowable from the builder: it depends on which lowering each clip's
/// curves turn out to be expressible under, and predicting that here would mean
/// duplicating those rules in a second place. Building and then halving keeps
/// the builder the only authority; the cost is logarithmic in the clip count and
/// every film that fits in the budget — which is most of them — is built once.
///
/// A single clip that exceeds the budget on its own is not split. It cannot be,
/// without cutting a shot, and a refused render is worse than a heavy one — so
/// it renders and says what it expects to cost.
fn build_passes<'a>(
    film: &'a Film,
    root: &Path,
    workdir: &Path,
) -> Result<(Vec<Pass<'a>>, Vec<String>), RenderError> {
    let ordered = ordered_video_clips(film)?;
    let budget = chains_per_pass();
    let fps = film.output.fps;
    let mut warnings: Vec<String> = Vec::new();
    // Each entry carries the clip index the range *before* it starts at, so a
    // pass that opens on a dissolve can name the pass whose tail it needs
    // without searching for it. `None` on the first range: there is nothing
    // before the start of the film, and inventing a donor there would put a
    // dissolve at t=0 that the IR never asked for.
    let mut todo: Vec<(usize, usize, Option<usize>)> = vec![(0, ordered.len(), None)];
    let mut done: Vec<Pass<'a>> = Vec::new();
    // Joins that landed on a dissolve, counted where it happens rather than
    // reconstructed afterwards, and the clips they cost a transition to.
    let mut dissolve_joins = 0usize;
    let mut dissolve_clips: Vec<(String, String)> = Vec::new();

    while let Some((lo, hi, prev_lo)) = todo.pop() {
        let group: Vec<&Clip> = ordered[lo..hi].to_vec();
        // Every render pass gets a numbered scratch name, so two passes cannot
        // point at one another's filtergraph even when a later run is reading an
        // earlier one's log. `plan` and `--plan-only` go through the unnumbered
        // path, so the graph an agent audits keeps the name it always had.
        let tag = format!(".p{lo}");
        // What this pass gives up to the next one, if there is a next one. Decided
        // from the range alone — `ordered[hi]` is the clip after it, whoever ends
        // up rendering it — so a pass does not have to know how the partition
        // turned out in order to be built correctly.
        let tail_trim = tail_given_up(&ordered, hi, fps);
        let built = build_pass(film, root, workdir, Some(&group), &tag, tail_trim)?;
        let chains = filter_chains(&built.filter_complex);

        if chains > budget && hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            todo.push((lo, mid, prev_lo));
            todo.push((mid, hi, Some(lo)));
            continue;
        }
        if chains > budget {
            warnings.push(format!(
                "clip `{}` needs {chains} filter chains on its own, over the budget of \
                 {budget}; that shot alone is expected to peak near {} MB. Shorten it, \
                 or give its curve fewer keys, and the render fits the budget again.",
                built.segments[0].clip_id,
                predicted_peak_mb(chains)
            ));
        }
        for w in &built.warnings {
            warnings.push(w.clone());
        }
        // Each pass gets its own destination, named after the clip it opens on.
        // A single pass is renamed onto the delivered file by `render`, so the
        // common case does not pay for a copy.
        if tail_trim > 0.0 {
            dissolve_joins += 1;
        }
        // The clip that opens this pass, when it opens one on a transition: that
        // transition is the one this join turned into a cut. Collected here so it
        // can be said once, with every clip in it, rather than once per clip.
        if lo > 0 {
            if let Some(t) = ordered[lo].transition_in.as_ref() {
                let secs = fps.frames_to_seconds(t.frames().0);
                if secs > 0.0 && !matches!(t, Transition::Cut) {
                    dissolve_clips.push((ordered[lo].id.clone(), transition_name(t).to_string()));
                }
            }
        }
        let dest = workdir.join(format!("pass{tag}.mp4"));
        let plan = assemble(film, &dest, built);
        done.push(Pass { clips: group, plan, chains });
    }
    // The worklist is a stack, so the halves come out in whatever order they were
    // pushed. Programme order is not optional: the passes are joined in this
    // order and nothing else records it.
    done.sort_by_key(|p| p.clips[0].at.0);
    if done.len() > 1 {
        // Disclosed here rather than at the point of execution, because the
        // split is the thing being paid for. Two costs, and they are not the
        // same cost:
        //
        // * Bitrate control runs per pass, so frames at a pass boundary are
        //   encoded as though the film started there: same picture, different
        //   bytes.
        // * A dissolve straddles the join, and two ffmpeg processes cannot share
        //   one `xfade`. The earlier pass gives up the d overlap frames — which
        //   is what keeps the film the declared length — and the join plays as a
        //   cut. The frame count stays exact; the pixels across the join do not.
        //
        // Both are the caller's to hear about before watching the file, and both
        // go away with a larger budget.
        let widest = done.iter().map(|p| p.chains).max().unwrap_or(0);
        warnings.push(format!(
            "rendered in {} passes of at most {widest} filter chains (~{} MB peak), \
             joined without re-encoding; bitrate control is per pass, so frames at a \
             pass boundary are encoded as if the film started there",
            done.len(),
            predicted_peak_mb(widest)
        ));
        if dissolve_joins > 0 {
            // One line, with the clips in it. Twenty-seven identical lines is
            // not a warning, it is a wall — and an agent reading `--json` has to
            // be able to tell which clips were affected without scrolling.
            dissolve_clips.sort();
            let named = dissolve_clips
                .iter()
                .map(|(id, kind)| format!("`{id}` ({kind})"))
                .collect::<Vec<_>>()
                .join(", ");
            warnings.push(format!(
                "{dissolve_joins} of those joins fall on a transition, which plays as a \
                 cut — two ffmpeg processes cannot share one xfade, and the overlap \
                 frames go to the later pass so the length stays exact. Affected: \
                 {named}. Raise FILM_LANG_PEAK_BUDGET_MB to keep more of the film in \
                 one process, at the peak that buys."
            ));
        }
    }
    Ok((done, warnings))
}

/// Join the passes' intermediates into the delivered file, without re-encoding.
///
/// `-c copy` is what makes this cost nothing but a remux: every pass was encoded
/// with the film's own encoder settings, so the frames and samples are already
/// final. The bitexact flags repeat the ones a pass used, because the container
/// is written by *this* invocation and would otherwise carry a creation time and
/// an encoder tag — which would make two renders of the same IR differ (SPEC C3).
fn join_passes(parts: &[PathBuf], out: &Path, workdir: &Path) -> Result<(), RenderError> {
    let mut list = String::new();
    for p in parts {
        // **Absolute**, and that is not tidiness. The concat demuxer resolves a
        // relative path against the directory the *list file* is in, not the
        // process working directory, so a workdir given as `target/x/.film-lang`
        // resolves its entries to `target/x/.film-lang/target/x/.film-lang/...`
        // and ffmpeg reports the doubled path rather than the real cause. A
        // Windows path reaches the demuxer with its separators flipped, since
        // backslashes would be read as escapes.
        let abs = std::fs::canonicalize(p).unwrap_or_else(|_| p.clone());
        list.push_str(&format!("file '{}'\n", abs.display().to_string().replace('\\', "/")));
    }
    let list_path = workdir.join("passes.txt");
    std::fs::write(&list_path, list)?;

    let args: Vec<String> = vec![
        "-hide_banner".into(),
        "-nostats".into(),
        "-y".into(),
        "-f".into(),
        "concat".into(),
        "-safe".into(),
        "0".into(),
        "-i".into(),
        list_path.display().to_string(),
        "-map".into(),
        "0:v:0".into(),
        "-map".into(),
        "0:a:0".into(),
        "-c".into(),
        "copy".into(),
        "-fflags".into(),
        "+bitexact".into(),
        "-flags:v".into(),
        "+bitexact".into(),
        "-map_metadata".into(),
        "-1".into(),
        out.display().to_string(),
    ];
    let result = film_media::exec::run("ffmpeg", &args);
    let _ = std::fs::remove_file(&list_path);
    result?;
    match std::fs::metadata(out) {
        Ok(m) if m.len() > 0 => Ok(()),
        _ => Err(RenderError::SilentNoOutput(out.to_path_buf())),
    }
}

/// Compile, then run.
///
/// The encoder is checked before ffmpeg is invoked. A hardware encoder that is
/// compiled in but unusable because the driver is too old otherwise produces
/// fifty lines of ffmpeg stderr and no output file; saying so up front, with a
/// working alternative, is the difference between a five-second fix and a
/// debugging session.
///
/// The film is rendered in as many ffmpeg processes as it takes to keep every
/// one of them under [`PEAK_BUDGET_MB`], and the pieces are joined without
/// re-encoding. Peak memory is therefore a constant of this program, not a
/// function of how long the film is — see [`build_passes`] for how the split is
/// chosen and [`crate::animate`] for the other half of the same bound, which
/// keeps a single shot's graph from growing with its own frame count.
pub fn render(
    film: &Film,
    root: &Path,
    out: &Path,
    workdir: &Path,
) -> Result<RenderReport, RenderError> {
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

    let (passes, warnings) = build_passes(film, root, workdir)?;
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::create_dir_all(workdir)?;

    // Run them in order, and keep each one's output: they are the join's inputs.
    // The filtergraph is not optional here — ffmpeg is about to read it — so it
    // is removed after that pass runs, not before.
    let mut rendered: Vec<PathBuf> = Vec::new();
    for p in &passes {
        let dest = p
            .plan
            .args
            .last()
            .map(PathBuf::from)
            .unwrap_or_else(|| workdir.join("pass.mp4"));
        film_media::exec::run("ffmpeg", &p.plan.args)?;
        p.plan.remove_script();
        // ffmpeg can exit 0 having written nothing useful, and a pass that
        // silently produced nothing would take the whole film with it.
        match std::fs::metadata(&dest) {
            Ok(m) if m.len() > 0 => {}
            _ => return Err(RenderError::SilentNoOutput(dest)),
        }
        rendered.push(dest);
    }

    if rendered.len() == 1 {
        // One pass already wrote the frames; only the container needs to be where
        // the caller asked for it.
        if rendered[0] != out {
            std::fs::rename(&rendered[0], out)?;
        }
    } else {
        join_passes(&rendered, out, workdir)?;
    }
    for p in &rendered {
        if p != out {
            let _ = std::fs::remove_file(p);
        }
    }

    let total_frames = passes.iter().fold(Frame(0), |a, p| Frame(a.0 + p.plan.total_frames.0));
    let duration_secs: f64 = passes.iter().map(|p| p.plan.duration_secs).sum();
    let segments: Vec<Segment> = passes
        .iter()
        .flat_map(|p| p.plan.segments.clone())
        .collect();
    let max_chains = passes.iter().map(|p| p.chains).max().unwrap_or(0);
    Ok(RenderReport {
        total_frames,
        duration_secs,
        segments,
        warnings,
        passes: passes.len(),
        max_chains,
        filter_script: workdir.join("filter_complex.txt"),
    })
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

    /// The `[label]` groups a chain consumes, in order.
    ///
    /// A chain is `inputs, filters, output`, so the leading bracketed groups
    /// are its inputs and whatever follows the last of them is the filter text.
    fn labels_in(chain: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut rest = chain.trim();
        while let Some(stripped) = rest.strip_prefix('[') {
            let Some((label, tail)) = stripped.split_once(']') else {
                break;
            };
            out.push(label.to_string());
            rest = tail;
        }
        out
    }

    /// The `settb` value that produced `label`, or `None` when the filter that
    /// produced it set no timebase.
    ///
    /// The timebase a label carries is the last thing written into it, so the
    /// answer is the last filter of the chain that emits it. Reading the graph
    /// back this way is the only way a unit test can ask the question `xfade`
    /// asks of it.
    fn timebase_of(fc: &str, label: &str) -> Option<String> {
        for chain in fc.split(';') {
            // `chain` is `inputs, filters, output`: peel the output label off
            // the end, then the input labels off the front, and what is left is
            // the filter text.
            let Some((head, _)) = chain.trim().rsplit_once(']') else {
                continue;
            };
            let Some((filters_src, out)) = head.rsplit_once('[') else {
                continue;
            };
            if out != label {
                continue;
            }
            let Some((_, filters)) = filters_src.split_once(']') else {
                return None;
            };
            let last = filters
                .trim_start_matches(',')
                .rsplit(',')
                .next()
                .unwrap_or_default();
            return last.strip_prefix("settb=").map(str::to_string);
        }
        None
    }

    /// The two labels every `xfade` in the graph is fed by, in graph order.
    fn xfade_inputs(fc: &str) -> Vec<(String, String)> {
        fc.split(';')
            .filter(|c| c.contains("xfade="))
            .map(|c| {
                let labels = labels_in(c);
                assert_eq!(labels.len(), 2, "an xfade takes two inputs: {c}");
                (labels[0].clone(), labels[1].clone())
            })
            .collect()
    }

    /// Every `xfade` in the graph is fed two inputs that agree on their
    /// timebase, and that timebase is the film's own frame rate.
    ///
    /// This is the invariant ffmpeg enforces at pad configuration and refuses
    /// the render over: `xfade` takes the timebase of its first input and
    /// errors if the second disagrees.
    fn assert_xfade_inputs_agree(fc: &str, tb: &str) {
        let pairs = xfade_inputs(fc);
        assert!(
            !pairs.is_empty(),
            "the film under test must contain a transition: {fc}"
        );
        for (a, b) in pairs {
            assert_eq!(
                timebase_of(fc, &a),
                Some(tb.to_string()),
                "input {a} is not settled at {tb}: {fc}"
            );
            assert_eq!(
                timebase_of(fc, &b),
                Some(tb.to_string()),
                "input {b} is not settled at {tb}: {fc}"
            );
        }
    }

    /// A crop that moves, which is the shape that forces a clip to be lowered
    /// into one chain per key and rejoined with `concat`.
    fn stepping_motion() -> film_ir::Motion {
        crop_motion(
            &[(0, 0.0), (10, 100.0), (100, 200.0)],
            film_ir::Interp::Discrete,
        )
    }

    /// Two clips joined by a 12-frame dissolve, either of which may be
    /// animated.
    ///
    /// A plain clip reaches the combine stage as one `trim,setpts,fps` chain
    /// at the film's own rate. An animated clip reaches it as a `concat` of
    /// its lowered spans, whose output timebase is AVTB. The four ways to pair
    /// those two shapes are the four ways this bug can be hit, and which pair
    /// is in front of you is not visible in the IR -- so all four are pinned.
    fn dissolving_pair(first_animated: bool, second_animated: bool) -> Film {
        let c1 = if first_animated {
            clip_with_motion("c1", "a", 0, 240, stepping_motion())
        } else {
            clip("c1", "a", 0, 240)
        };
        let c2 = if second_animated {
            clip_with_motion("c2", "a", 228, 240, stepping_motion())
        } else {
            clip("c2", "a", 228, 240)
        };
        let mut f = film_with(vec![c1, c2], vec![asset("a", 30.0, true)]);
        f.tracks[0].clips[1].transition_in = Some(Transition::Dissolve { frames: Frame(12) });
        f
    }

    /// Plans a film and asserts its `xfade` inputs agree, returning the graph.
    fn settled_xfade_of(f: &Film, tb: &str) -> String {
        let p = plan(f, &tmp(), &tmp().join("o.mp4"), &tmp()).unwrap();
        assert_xfade_inputs_agree(&p.filter_complex, tb);
        p.filter_complex
    }

    #[test]
    fn a_discrete_motion_emits_one_window_per_key() {
        // The shape the lowering exists for: three keys, three windows, however
        // many frames the clip is long. A `discrete` curve only changes at its
        // keys, so this is the one case where the per-frame lowering is already
        // O(keys) — and the reason a *linear* curve, which changes every frame,
        // is the one that costs memory.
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
            span_chains(&p.filter_complex).len(),
            3,
            "one video window per key: {}",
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
        // boundary, so the spans tile the clip with no frame doubled and none
        // dropped. A span cut out of a shared head names its window by frame
        // index rather than by a six-decimal timestamp, which is the same
        // property stated more directly than `start=0.416667` was.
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
        let mut windows: Vec<(i64, i64)> = span_chains(&p.filter_complex)
            .iter()
            .map(|c| {
                let at = c.find("trim=start_frame=").expect("no frame-index window");
                let rest = &c[at + "trim=start_frame=".len()..];
                let (from, rest) = rest.split_once(":end_frame=").expect("no end");
                let (to, _) = rest.split_once(',').expect("no comma");
                (from.parse().unwrap(), to.parse().unwrap())
            })
            .collect();
        windows.sort_unstable();
        assert_eq!(
            windows,
            vec![(0, 24), (24, 48), (48, 240)],
            "spans must tile the clip on whole frames: {}",
            p.filter_complex
        );
        // Contiguous and gapless is the assertion that matters: each window
        // starts exactly where the previous one ended.
        for pair in windows.windows(2) {
            assert_eq!(pair[0].1, pair[1].0, "a frame gap at {pair:?}");
        }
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
        //
        // The even-ising is stated twice, because it now happens in two places
        // that have to agree: in Rust, to choose the run's finish, and inside the
        // expression ffmpeg evaluates. If they drift, a span's declared geometry
        // stops describing the crop it emits, and the mismatch only shows up as
        // an `concat` failure naming neither of them.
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
        assert_eq!(
            even_pixel(101.0),
            100,
            "101 rounds to 101 and then drops to the even number below it"
        );
        assert_eq!(even_pixel(100.0), 100, "already even");
        assert_eq!(even_pixel(0.0), 2, "never below 2: yuv420p needs a real picture");
        let chain = &span_chains(&p.filter_complex)[0];
        assert!(
            chain.contains("w=100:h=100"),
            "the crop must be even-sized for 4:2:0: {chain}"
        );
    }

    fn scale_motion(keys: &[(i64, f64)]) -> film_ir::Motion {
        film_ir::Motion {
            scale: Some(linear_curve(keys)),
            ..film_ir::Motion::default()
        }
    }

    /// The label a chain hands on.
    fn out_label(chain: &str) -> &str {
        let at = chain.rfind('[').unwrap_or(chain.len());
        chain[at + 1..].trim_end_matches(']')
    }

    /// The picture chain of every span of an animated clip, in order.
    ///
    /// A span hands on `mv<i>_<j>`. The head a whole clip now shares is
    /// `mvh<i>`, and the fan-out that carries the head to the spans is
    /// `mvp<i>_<j>`, so the third character is what tells a span from either
    /// of those. Selecting by label rather than by `:v]trim=` keeps this
    /// honest whichever shape the clip took.
    fn span_chains(fc: &str) -> Vec<String> {
        fc.split(';')
            .filter(|s| {
                out_label(s)
                    .strip_prefix("mv")
                    .and_then(|rest| rest.as_bytes().first())
                    .is_some_and(u8::is_ascii_digit)
            })
            .map(body)
            .map(str::to_string)
            .collect()
    }

    /// A chain with its trailing `[label]` removed, so two chains can be
    /// compared on their filters alone.
    fn body(chain: &str) -> &str {
        let at = chain.rfind('[').unwrap_or(chain.len());
        &chain[..at]
    }

    /// The filters in a run that decide the size it hands to `concat`.
    ///
    /// Everything after the animated `scale=`, which the expression path spells
    /// `scale=w='iw*<expr>':h='ih*<expr>'` with an optional `eval=frame`, and
    /// the per-frame path spells `scale=iw*<S>:ih*<S>`. Both are recognised, so
    /// a test written about the geometry says the same thing whichever lowering
    /// the builder chose — and if that ever stops being true, the test is what
    /// notices.
    fn geometry_after_scale(chain: &str) -> &str {
        let at = if let Some(p) = chain.find("scale=w='") {
            // `scale=w='A':h='B'[:eval=frame]` — step past both quotes.
            let after_w = &chain[p + "scale=w='".len()..];
            let (_, after_a) = after_w.split_once('\'').expect("unterminated w");
            let after_h = after_a.strip_prefix(":h='").expect("no h");
            let (_, after_b) = after_h.split_once('\'').expect("unterminated h");
            after_b
        } else {
            let p = chain.find("scale=iw*").expect("no scale in chain");
            let rest = &chain[p..];
            &rest[rest.find(',').expect("scale is the last filter") + 1..]
        };
        // `eval=frame` is the flag, not a filter.
        at.strip_prefix(":eval=frame,").unwrap_or(at)
    }

    /// The `scale` factor a run's chain multiplies by, as written.
    fn scale_value(chain: &str) -> &str {
        if let Some(p) = chain.find("scale=w='iw*") {
            let rest = &chain[p + "scale=w='iw*".len()..];
            &rest[..rest.find('\'').expect("unterminated scale expression")]
        } else {
            let p = chain.find("scale=iw*").expect("no scale in chain");
            let rest = &chain[p + "scale=iw*".len()..];
            &rest[..rest.find(':').expect("malformed scale")]
        }
    }

    #[test]
    fn an_animated_scale_gives_every_span_the_same_geometry() {
        // The defect: each span emitted its own `scale=iw*S:ih*S`, and `concat`
        // compares width, height *and* SAR across its inputs. Measured on a
        // 1.0 -> 1.5 ramp, span 1 came out 1293x727 at SAR 11632:11637 while
        // span 0 was 1920x1080 at 1:1, and the join failed naming neither the
        // motion nor the clip.
        let mut c = clip_with_motion("c1", "a", 0, 24, scale_motion(&[(0, 1.2), (24, 1.5)]));
        c.intent = Some("t".into());
        let f = film_with(vec![c], vec![asset("a", 10.0, true)]);
        let p = plan(&f, Path::new("."), Path::new("out.mp4"), &tmp()).unwrap();
        let chains = span_chains(&p.filter_complex);
        assert_eq!(chains.len(), 24, "{}", p.filter_complex);

        // The scale really does differ per span, or this proves nothing.
        let mut scales: Vec<&str> = chains.iter().map(|c| scale_value(c)).collect();
        scales.sort_unstable();
        scales.dedup();
        assert_eq!(scales.len(), 24, "one scale value per span");

        // The geometry each span hands to `concat` must be byte-identical.
        let mut geometry: Vec<&str> = chains.iter().map(|c| geometry_after_scale(c)).collect();
        geometry.sort_unstable();
        geometry.dedup();
        assert_eq!(
            geometry,
            vec!["crop=1920:1080,setsar=1,format=yuv420p"],
            "every span must land on the output canvas, got {geometry:?}"
        );
    }

    #[test]
    fn a_push_in_scale_crops_its_overflow_instead_of_refitting() {
        // The one thing that must never come back: refitting a scaled frame
        // with `force_original_aspect_ratio`. A uniform zoom does not change
        // the aspect ratio, so that refit is the identity — it undoes the zoom
        // exactly and leaves a picture that is identical to the untransformed
        // one apart from resampling blur. Measured on a bar pattern at 1.25x,
        // the refit put the bars back at x=80 and x=240, the untransformed
        // positions, while cropping the overflow moved them to 140 and 340.
        //
        // So the push-in has to *discard* the overflow, and the test asserts the
        // aspect-preserving refit is absent from the tail of the chain.
        let mut c = clip_with_motion("c1", "a", 0, 24, scale_motion(&[(0, 1.2), (24, 1.5)]));
        c.intent = Some("t".into());
        let f = film_with(vec![c], vec![asset("a", 10.0, true)]);
        let p = plan(&f, Path::new("."), Path::new("out.mp4"), &tmp()).unwrap();
        let chains = span_chains(&p.filter_complex);
        for chain in &chains {
            let tail = geometry_after_scale(chain);
            assert!(
                tail.starts_with("crop=1920:1080"),
                "a zoomed-in span must crop its overflow: {tail}"
            );
            assert!(
                !tail.contains("force_original_aspect_ratio"),
                "an aspect-preserving refit cancels a uniform zoom: {tail}"
            );
        }
    }

    #[test]
    fn a_pull_back_scale_is_centred_on_black() {
        // The other arm. Below 1.0 there is no picture outside the frame to
        // reveal, so the honest result is the picture shrinking onto black —
        // and `pad` is the only one of the three that cannot fail on a frame
        // larger than the canvas.
        let mut c = clip_with_motion("c1", "a", 0, 24, scale_motion(&[(0, 0.9), (24, 0.5)]));
        c.intent = Some("t".into());
        let f = film_with(vec![c], vec![asset("a", 10.0, true)]);
        let p = plan(&f, Path::new("."), Path::new("out.mp4"), &tmp()).unwrap();
        let chains = span_chains(&p.filter_complex);
        let mut geometry: Vec<&str> = chains.iter().map(|c| geometry_after_scale(c)).collect();
        geometry.sort_unstable();
        geometry.dedup();
        assert_eq!(
            geometry,
            vec!["pad=1920:1080:(ow-iw)/2:(oh-ih)/2:color=black,setsar=1,format=yuv420p"],
            "a pull-back pads onto the canvas, got {geometry:?}"
        );    }

    #[test]
    fn an_animated_crop_is_refitted_onto_the_output_canvas() {
        // Same defect, other branch. `crop` already even-ized its own width
        // and height, but nothing made two spans agree, so a 640x360 window
        // and a 641x360 one still failed the join. The window is a reframe:
        // it is fitted to the canvas and centred, which is what makes a small
        // window play back large — the digital push-in the IR documents.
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
        let chains = span_chains(&p.filter_complex);
        assert_eq!(chains.len(), 3, "{}", p.filter_complex);
        let expected = "scale=1920:1080:force_original_aspect_ratio=decrease,\
                        pad=1920:1080:(ow-iw)/2:(oh-ih)/2:color=black,\
                        setsar=1,format=yuv420p";
        for chain in &chains {
            assert!(
                chain.ends_with(expected),
                "every crop span must be refitted onto the canvas: {chain}"
            );
        }
    }

    #[test]
    fn a_motion_scale_never_leaves_a_span_at_its_own_size() {
        // The invariant in one assertion, over both branches: no span chain may
        // end on a size of its own. `concat` compares width, height and SAR, so
        // a size computed from a float is a render-time failure, and a size
        // left to ffmpeg's rounding is worse — it is a different answer per
        // span. The canvas is spelled with the document's own integers.
        for m in [
            scale_motion(&[(0, 1.2), (24, 1.5)]),
            scale_motion(&[(0, 0.9), (24, 0.5)]),
            crop_motion(&[(0, 0.0), (10, 100.0)], film_ir::Interp::Discrete),
        ] {
            let mut c = clip_with_motion("c1", "a", 0, 24, m);
            c.intent = Some("t".into());
            let f = film_with(vec![c], vec![asset("a", 10.0, true)]);
            let p = plan(&f, Path::new("."), Path::new("out.mp4"), &tmp()).unwrap();
            for chain in span_chains(&p.filter_complex) {
                assert!(
                    chain.contains("setsar=1"),
                    "a span that does not reset its SAR cannot join: {chain}"
                );
                // From the last motion filter on, the canvas must be named with
                // the document's own integers. Both spellings of `scale` are
                // listed: the per-frame path writes `scale=iw*S` and the
                // expression path writes `scale=w='iw*<expr>'`.
                let at = ["crop=w=", "scale=w='iw*", "scale=iw*", "rotate="]
                    .iter()
                    .filter_map(|m| chain.rfind(m))
                    .max()
                    .unwrap_or(0);
                assert!(
                    chain[at..].contains("1920:1080"),
                    "a span must name the output canvas: {}",
                    &chain[at..]
                );
            }
        }
    }

    #[test]
    fn the_canvas_fit_is_the_last_filter_whatever_the_transform_is() {
        // Regression, and the sharpest ordering edge in this file. The fit has
        // to be the *last* filter, not merely present: a `rotate` after it
        // re-grows the frame and the join fails again, measured at 959x1301
        // against a 1280x720 canvas. Rotation's own size is not predictable to
        // the pixel, so it always takes the aspect-preserving fit, which
        // accepts any input size.
        let m = film_ir::Motion {
            scale: Some(linear_curve(&[(0, 1.2), (24, 1.5)])),
            rotate: Some(linear_curve(&[(0, 1.0), (24, 6.0)])),
            ..film_ir::Motion::default()
        };
        let mut c = clip_with_motion("c1", "a", 0, 24, m);
        c.intent = Some("t".into());
        let f = film_with(vec![c], vec![asset("a", 10.0, true)]);
        let p = plan(&f, Path::new("."), Path::new("out.mp4"), &tmp()).unwrap();
        let chains = span_chains(&p.filter_complex);
        assert_eq!(chains.len(), 24, "{}", p.filter_complex);
        for chain in &chains {
            assert!(chain.contains("rotate="), "expected a rotation in {chain}");
            let at = chain.rfind("rotate=").expect("rotate");
            assert!(
                chain[at..].contains("force_original_aspect_ratio"),
                "the fit must follow the rotation, not precede it: {}",
                &chain[at..]
            );
        }
    }

    #[test]
    fn a_clip_with_no_motion_keeps_the_original_picture_tail() {
        // The fit moved into a helper so the motion branches could share it.
        // The clip that has no animation must come out of that refactor as the
        // same string it always was, or every existing project changes output.
        let f = film_with(vec![clip("c1", "a", 0, 240)], vec![asset("a", 10.0, true)]);
        let chain = video_chain(&f);
        assert!(
            chain.ends_with(
                "fps=24,scale=1920:1080:force_original_aspect_ratio=decrease,\
                 pad=1920:1080:(ow-iw)/2:(oh-ih)/2:color=black,setsar=1,\
                 format=yuv420p[v0]"
            ),
            "the v0.1 picture tail changed: {chain}"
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

    /// The number of canvas normalisations in a graph, counted by the filter
    /// that does the work rather than by a marker this file controls.
    fn normalisations(fc: &str) -> usize {
        fc.matches("force_original_aspect_ratio").count()
    }

    #[test]
    fn the_budget_bounds_a_film_and_says_so_when_one_clip_cannot_fit() {
        // The constant-memory property, and the limit of it, stated together
        // because stating either alone is misleading.
        //
        // Peak memory follows the links one ffmpeg process is asked for, so
        // bounding those is the mechanism. The bound is reached by splitting
        // *between* clips — a clip cannot be cut without cutting the shot, which
        // is a decision for a person and not for a memory ceiling.
        //
        // So: a film of many ordinary clips is bounded, and a film whose longest
        // single animated clip is itself over the budget is not. That case says
        // so out loud, with the chain count it is about to use, rather than
        // quietly spending the memory.
        let budget = chains_per_pass();

        // 40 frames of zoom is 80 chains a clip: 20 clips fit several to a pass.
        let mut clips = Vec::new();
        let mut at = 0;
        for i in 0..20 {
            clips.push(ramped(&format!("c{i}"), "a", at, 40));
            at += 40;
        }
        let f = film_with(clips, vec![asset("a", 60.0, true)]);
        let (passes, _) = build_passes(&f, &tmp(), &tmp()).unwrap();
        assert!(passes.len() > 1, "20 x 40 frames must not fit one graph: {} passes, chains {:?}", passes.len(), passes.iter().map(|p| p.chains).collect::<Vec<_>>());
        for p in &passes {
            assert!(
                p.chains <= budget,
                "a pass of {} chains is over the budget of {budget}",
                p.chains
            );
            assert!(predicted_peak_mb(p.chains) <= PEAK_BUDGET_MB);
        }
        let mut last = i64::MIN;
        for p in &passes {
            let start = p.clips[0].at.0;
            assert!(start > last, "passes must advance through the film");
            last = start;
        }

        // And the one case that cannot be bounded is reported, not absorbed.
        let long = vec![ramped("c1", "a", 0, budget as i64 * 2)];
        let f = film_with(long, vec![asset("a", 60.0, true)]);
        let (passes, warnings) = build_passes(&f, &tmp(), &tmp()).unwrap();
        assert_eq!(passes.len(), 1, "one clip cannot be split without cutting the shot");
        assert!(
            warnings.iter().any(|w| w.contains("over the budget")),
            "a clip that cannot be bounded must say so: {warnings:?}"
        );
    }

    #[test]
    fn a_split_render_discloses_the_seam_it_costs() {
        // Splitting is not free, and there are two costs, both said out loud
        // rather than discovered by comparing two renders:
        //
        // * bitrate control runs per pass, so frames at a boundary are encoded
        //   as though the film started there;
        // * a dissolve cannot straddle two ffmpeg processes, so it plays as a cut.
        //
        // Every boundary here is a dissolve, placed to overlap by exactly the 6
        // frames it declares, because a film of hard cuts would not exercise the
        // second cost at all — and neither would any of the four films this was
        // found on: 41 dissolves, 7, 1 and 5, and not one cut between them.
        let mut clips = Vec::new();
        let mut at = 0;
        for i in 0..20 {
            if i > 0 {
                at += 34;
            }
            let mut c = ramped(&format!("c{i}"), "a", at, 40);
            if i > 0 {
                c.transition_in = Some(Transition::Dissolve { frames: Frame(6) });
            }
            clips.push(c);
        }
        let f = film_with(clips, vec![asset("a", 60.0, true)]);
        let (passes, warnings) = build_passes(&f, &tmp(), &tmp()).unwrap();
        assert!(passes.len() > 1);
        assert!(
            warnings.iter().any(|w| w.contains("without re-encoding")),
            "a split render must disclose the seam: {warnings:?}"
        );

        // And the transitions the split flattened are said **once**, naming the
        // clips. Said per clip, the 43-clip contest film produced 27 identical
        // lines, and a warning repeated 27 times is not information — an agent
        // reading `--json` cannot tell which clips were affected without
        // scrolling past them.
        let mentioning: Vec<&String> = warnings
            .iter()
            .filter(|w| w.contains("plays as a cut"))
            .collect();
        assert_eq!(
            mentioning.len(),
            1,
            "the flattened transitions belong in one warning, not {}: {warnings:?}",
            mentioning.len()
        );
        let w = mentioning[0];
        let named = passes
            .iter()
            .filter(|p| p.clips[0].at.0 > 0)
            .filter(|p| p.clips[0].transition_in.is_some())
            .count();
        assert!(named > 0, "the film must actually open passes on a transition");
        for p in passes.iter().filter(|p| p.clips[0].at.0 > 0) {
            assert!(
                w.contains(&format!("`{}`", p.clips[0].id)),
                "`{}` opened a pass on a transition but the warning does not name it: {w}",
                p.clips[0].id
            );
        }
    }

    #[test]
    fn a_film_that_fits_is_rendered_in_one_pass() {
        // The other half: the bound must not cost a seam where none is needed.
        let f = film_with(vec![ramped("c1", "a", 0, 24)], vec![asset("a", 10.0, true)]);
        let (passes, _) = build_passes(&f, &tmp(), &tmp()).unwrap();
        assert_eq!(passes.len(), 1, "a 24-frame ramp fits the budget");
    }

    #[test]
    fn the_budget_is_derived_from_the_memory_ceiling() {
        // A budget nobody can trace to a number is a number nobody can argue
        // with, which is the same as no budget.
        assert_eq!(
            chains_per_pass(),
            (PEAK_BUDGET_MB - PEAK_FLOOR_MB) / CHAIN_MB,
            "the chain budget is the memory ceiling minus the floor, over the per-chain cost"
        );
        assert!(
            predicted_peak_mb(chains_per_pass()) <= PEAK_BUDGET_MB,
            "a full pass must land inside the ceiling"
        );
    }

    #[test]
    fn splitting_a_film_does_not_change_its_length() {
        // The regression that mattered most, because it was silent. A dissolve
        // consumes overlap, so a pair of clips joined by one plays fewer frames
        // than they hold. Split the render between them and both halves still
        // rendered their own copy of the overlap, and the film came out long by
        // d frames at every boundary: `two.film` measured **180 split against
        // 168** in a single process, and a 43-pass render of a 43-clip film came
        // out 534 frames long. Exit code 0, playable file, no warning.
        //
        // So the partition is not allowed to be a statement about length. The
        // passes of a split render must add up to exactly the one graph.
        let mut clips = Vec::new();
        let mut at = 0;
        for i in 0..20 {
            // Placed to overlap by exactly the 6 frames the transition declares,
            // because E025 insists the placement and the overlap agree — and so
            // the advance has to happen *before* the clip is placed, not after.
            if i > 0 {
                at += 34;
            }
            let mut c = ramped(&format!("c{i}"), "a", at, 40);
            // Every boundary a dissolve, which is the case that used to break:
            // all four measurement films are dissolve-chained with not one cut.
            if i > 0 {
                c.transition_in = Some(Transition::Dissolve { frames: Frame(6) });
            }
            clips.push(c);
        }
        let f = film_with(clips, vec![asset("a", 60.0, true)]);

        let whole = build(&f, &tmp(), &tmp()).unwrap();
        let (passes, _) = build_passes(&f, &tmp(), &tmp()).unwrap();
        assert!(
            passes.len() > 1,
            "20 x 40 animated frames must not fit one graph, or this test proves nothing"
        );

        let split_frames: i64 = passes.iter().map(|p| p.plan.total_frames.0).sum();
        assert_eq!(
            split_frames,
            whole.total_frames.0,
            "a split render is {} frames against {} in one process: {} passes, {:?}",
            split_frames,
            whole.total_frames.0,
            passes.len(),
            passes.iter().map(|p| p.plan.total_frames.0).collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_pass_gives_up_the_frames_the_next_one_blends_over() {
        // The other half of the same property, from the inside: the overlap is
        // not in both passes, it is handed across. A pass that ends on a
        // dissolve has to give up the frames the blend consumes, and it has to
        // give up the *right* number — a clip at 2x gives up twice as many
        // source frames as timeline frames, and getting that wrong is a film
        // that is a fraction of a second too long with nothing to say so.
        let mut a = clip("c1", "a", 0, 100);
        a.transition_in = None;
        let mut b = clip("c2", "a", 94, 100);
        b.transition_in = Some(Transition::Dissolve { frames: Frame(6) });
        let mut c = clip("c3", "a", 188, 100);
        c.transition_in = Some(Transition::Dissolve { frames: Frame(6) });
        let f = film_with(vec![a, b.clone(), c], vec![asset("a", 10.0, true)]);
        let built = build(&f, &tmp(), &tmp()).unwrap();

        // 100 + 100 - 6 + 100 - 6
        assert_eq!(
            built.total_frames.0,
            288,
            "three clips and two 6-frame dissolves play 288 frames, not 300"
        );

        // And the pass that carries the first two clips stops 6 frames short of
        // where it used to, because the third clip blends over them.
        let c3 = clip("c3", "a", 188, 100);
        let mut c3_in = c3.clone();
        c3_in.transition_in = Some(Transition::Dissolve { frames: Frame(6) });
        let trim = tail_given_up(&[&clip("c1", "a", 0, 100), &b, &c3_in], 2, FPS);
        assert!(trim > 0.0, "a boundary on a dissolve must give frames up");
        // And a range that ends the film gives nothing up, or the last clip of
        // every film would lose its tail to a join that does not exist.
        assert_eq!(tail_given_up(&[&clip("c1", "a", 0, 100)], 1, FPS), 0.0);
    }

    /// A clip of `len` frames with a scale ramp, so the per-frame lowering cuts
    /// it once per frame and the chain count is the frame count.
    ///
    /// The curve is on the *source* clock on purpose. A timeline-clock curve
    /// would be shifted by each clip's own `at`, so the same clip placed later
    /// on the programme would get a different move — and twenty copies of one
    /// asset at twenty positions is exactly the case where that is wrong.
    fn ramped(id: &str, asset: &str, at: i64, len: i64) -> Clip {
        let scale = film_ir::Curve::new(
            film_ir::Timebase::SourceFrame,
            film_ir::Interp::Linear,
            vec![
                film_ir::KeyValue { at: Frame(0), value: 1.0 },
                film_ir::KeyValue { at: Frame(len), value: 1.5 },
            ],
        );
        let mut c = clip_with_motion(
            id,
            asset,
            at,
            len,
            film_ir::Motion { scale: Some(scale), ..film_ir::Motion::default() },
        );
        c.intent = Some("t".into());
        c
    }

    #[test]
    fn a_continuous_zoom_costs_one_chain_per_frame_and_that_is_the_known_cost() {
        // The cost, stated as an assertion so it cannot be forgotten.
        //
        // ffmpeg opens a frame pool per filter link when it configures the
        // graph, so peak memory follows the *link* count, and a `linear` curve
        // changes on every frame, so the per-frame lowering gives one chain per
        // frame. That is the whole reason render memory used to grow with the
        // length of the film.
        //
        // The fix is not in this function — it is `build_passes`, which bounds
        // the links any one ffmpeg process is asked for. The tests below and
        // there cover it. This one is here to fail loudly if anyone finds a way
        // to make this number smaller and cannot say why the memory is still
        // bounded.
        for len in [4i64, 24, 240] {
            let mut c = clip_with_motion(
                "c1",
                "a",
                0,
                len,
                scale_motion(&[(0, 1.2), (len, 1.5)]),
            );
            c.intent = Some("t".into());
            let f = film_with(vec![c], vec![asset("a", 120.0, true)]);
            let p = plan(&f, Path::new("."), Path::new("out.mp4"), &tmp()).unwrap();
            assert_eq!(
                span_chains(&p.filter_complex).len() as i64,
                len,
                "{len} frames, {len} chains — this is the cost `build_passes` bounds"
            );
        }
    }

    #[test]
    fn the_expression_lowering_is_off_because_ffmpeg_freezes_n() {
        // The measurement that closed the other door, pinned so it is re-run
        // rather than re-litigated.
        //
        // `scale=eval=frame` with a per-frame `n` is how a shot would collapse
        // into one chain. Measured on ffmpeg 9.0.2 it returns the same value on
        // every frame: encoding the value as the output width
        // (`scale=w='100+100*n/19':h=1:eval=frame`) and reading each frame's
        // width gives 105 on all 20 frames, and `t*24` gives 100 on all 20. The
        // frames are distinct — `showinfo` on the same stream counts 0..19 — so
        // it is the expression's view of them that is frozen.
        //
        // Consequence, measured end to end: with the switch on, a 20-frame
        // push-in renders as one fixed zoom and every frame but the last
        // differs from the per-frame renderer by up to 255 luma levels. So it
        // is opt-in and off, and what makes render memory constant is
        // `build_passes` bounding the links per process instead.
        let mut c = clip_with_motion("c1", "a", 0, 24, scale_motion(&[(0, 1.2), (24, 1.5)]));
        c.intent = Some("t".into());
        let f = film_with(vec![c], vec![asset("a", 10.0, true)]);
        let p = plan(&f, Path::new("."), Path::new("out.mp4"), &tmp()).unwrap();
        assert!(
            !p.filter_complex.contains("eval=frame"),
            "the default renderer must be the per-frame one: {}",
            p.filter_complex
        );
        assert_eq!(
            span_chains(&p.filter_complex).len(),
            24,
            "one chain per frame, which is the measured cost and not a bug"
        );
    }

    #[test]
    fn an_animated_rate_keeps_a_chain_of_its_own_per_span() {
        // The other side of the gate in `shares_one_normalisation`. A rate that
        // moves needs its own `setpts` before `fps`, so the spans cannot share
        // a head — and the honest answer to that is the old shape, not a
        // normalisation applied once at a rate that is wrong for most of the
        // clip. Pinned so a later widening of the gate has to argue with this.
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
        let spans = span_chains(&p.filter_complex).len();
        assert_eq!(spans, 3, "{}", p.filter_complex);
        // Two per span, not one: the tail fit that puts the source on the canvas
        // and the crop's own refit back onto it after the window moved. Neither
        // is the head's, which is the whole reason this shape is kept.
        assert_eq!(
            normalisations(&p.filter_complex),
            2 * spans,
            "a moving rate keeps a chain per span: {}",
            p.filter_complex
        );
        assert!(
            !p.filter_complex.contains("split=outputs="),
            "no fan-out without a shared head: {}",
            p.filter_complex
        );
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
        //
        // A clip only reaches a `concat` of its own when it has more than one
        // run, so this fixture is a scale that starts at exactly 1.0 and leaves
        // it: two runs, and the join between them is the thing under test.
        let mut c = clip_with_motion(
            "c1",
            "a",
            0,
            240,
            crop_motion(
                &[
                    (0, 0.0),
                    (10, 40.0),
                    (100, 120.0),
                ],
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
        // The graph is no longer on the command line — it is read from the
        // scratch file by `-filter_complex_script` — so the conform has to be
        // asserted where it now lives.
        assert!(
            p.filter_complex.contains("format=yuv420p[vdout]"),
            "no chroma conformance: {}",
            p.filter_complex
        );
        assert!(
            p.filter_complex
                .contains("[afinal]aresample=48000:async=1[adout]"),
            "no sample-rate conformance on the delivered stream: {}",
            p.filter_complex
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

    /// The bug this file's timebase rule exists for, pinned on all four ways
    /// a transition can be fed.
    ///
    /// An animated clip is lowered into one chain per key and rejoined with
    /// `concat`, whose output timebase is AVTB; a plain clip is a single
    /// `fps` chain at the film's own rate. `xfade` takes the timebase of its
    /// first input and refuses a second that disagrees, so *any* mix of the two
    /// shapes used to fail at filter configuration with
    ///
    ///     First input link main timebase (1/1000000) do not match the
    ///     corresponding second input link xfade timebase (1/24)
    ///
    /// and the failure named whichever side was the concat. One test per
    /// pairing, because "the xfade inputs agree" is the property and it can
    /// only be claimed for a pairing that was actually planned.
    #[test]
    fn a_dissolve_between_two_plain_clips_settles_both_inputs() {
        let fc = settled_xfade_of(&dissolving_pair(false, false), "1/24");
        assert!(fc.contains("settb=1/24"), "{fc}");
    }

    #[test]
    fn a_dissolve_from_a_plain_clip_into_an_animated_one_settles_both_inputs() {
        settled_xfade_of(&dissolving_pair(false, true), "1/24");
    }

    #[test]
    fn a_dissolve_from_an_animated_clip_into_a_plain_one_settles_both_inputs() {
        settled_xfade_of(&dissolving_pair(true, false), "1/24");
    }

    #[test]
    fn a_dissolve_between_two_animated_clips_settles_both_inputs() {
        settled_xfade_of(&dissolving_pair(true, true), "1/24");
    }

    /// The accumulator is an input too.
    ///
    /// A hard cut hands the next `xfade` a `concat` output, so settling the
    /// clips is not enough and settling only the incoming clip is not enough;
    /// every input of every `xfade` has to be settled, including the one that
    /// came out of the previous combine step.
    #[test]
    fn a_dissolve_after_a_hard_cut_settles_the_concat_it_inherits() {
        let mut f = film_with(
            vec![
                clip_with_motion("c1", "a", 0, 240, stepping_motion()),
                clip("c2", "a", 240, 240),
                clip("c3", "a", 468, 240),
            ],
            vec![asset("a", 30.0, true)],
        );
        f.tracks[0].clips[2].transition_in = Some(Transition::Dissolve { frames: Frame(12) });
        let fc = settled_xfade_of(&f, "1/24");
        assert!(
            fc.contains("concat=n=2:v=1:a=0"),
            "c2->c3 must stay a hard cut: {fc}"
        );
        // And the blend is fed the cut's output — a `concat`, so AVTB — not a
        // clip chain, which is why settling the clips alone is not enough.
        assert!(
            fc.contains("[vx1]settb=1/24[vt2a]"),
            "the cut's own output must be settled before the dissolve: {fc}"
        );
    }

    /// NTSC settles to its own rate, exactly.
    ///
    /// `settb` counts ticks per second, so 23.976 is `1001/24000` — a rational,
    /// not `1/23.976`, and not the AVTB the concat hands on. A 23.976 film
    /// that animates anything is the same bug one rate away from the 24 case.
    #[test]
    fn an_ntsc_film_settles_to_its_own_rational_timebase() {
        let ntsc = Fps {
            num: 24000,
            den: 1001,
        };
        let mut f = dissolving_pair(true, false);
        f.output.fps = ntsc;
        f.tracks[0].clips[1].at = Frame(228);
        let p = plan(&f, &tmp(), &tmp().join("o.mp4"), &tmp()).unwrap();
        assert_xfade_inputs_agree(&p.filter_complex, "1001/24000");
        assert!(
            !p.filter_complex.contains("settb=1/24"),
            "a rational rate must not be rounded to a decimal one: {}",
            p.filter_complex
        );
    }

    /// The audio side is left alone, deliberately.
    ///
    /// `acrossfade` was measured against the same mixed pair this fix settles
    /// for video — a `concat` output at AVTB against a single chain at
    /// 1/48000, and the same mix three deep — and it accepts them, decoding to
    /// bit-identical samples either way. Pinning the absence stops a later
    /// reader from "fixing" it symmetrically and changing audio that measured
    /// identical.
    #[test]
    fn the_audio_fade_is_not_settled_and_needs_no_settling() {
        let fc = settled_xfade_of(&dissolving_pair(true, true), "1/24");
        assert!(fc.contains("acrossfade=d="), "{fc}");
        assert!(
            !fc.contains("asettb="),
            "acrossfade copes with a mixed timebase: {fc}"
        );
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

    /// A work directory for the tests that inspect the scratch graph, removed
    /// when the test ends so a failed assertion cannot leave one behind.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!("film-render-script-{tag}"));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).expect("temp dir");
            Self(p)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// `CreateProcess` refuses a command line past this and reports it as
    /// ERROR_FILENAME_EXCED_RANGE — "the file name or extension is too long",
    /// os error 206 — which names neither the graph nor its length.
    const CMDLINE_LIMIT: usize = 32_767;

    /// The graph reaches ffmpeg as a file, and argv carries only its path.
    #[test]
    fn the_filter_graph_travels_as_a_file_that_argv_only_names() {
        let w = Scratch::new("file");
        let f = film_with(vec![clip("c1", "a", 0, 48)], vec![asset("a", 10.0, true)]);
        let p = plan(&f, Path::new("."), Path::new("out.mp4"), w.path()).unwrap();

        // `-/option <file>` is the form ffmpeg 9 accepts; the older
        // `-filter_complex_script` spelling no longer exists in it.
        let at = p
            .args
            .iter()
            .position(|a| a == "-/filter_complex")
            .expect("the graph is passed by file, not inline");
        assert_eq!(
            p.args[at + 1],
            p.filter_script.display().to_string(),
            "the flag must name the plan's own file"
        );
        assert!(
            !p.args.iter().any(|a| a == "-filter_complex"),
            "the graph is still inline: {}",
            p.command_line()
        );
        assert!(
            !p.args.iter().any(|a| a.contains("trim=")),
            "no fragment of the graph may ride on argv: {}",
            p.command_line()
        );

        assert!(
            p.filter_script.is_file(),
            "{} was never written",
            p.filter_script.display()
        );
        assert_eq!(
            std::fs::read_to_string(&p.filter_script).unwrap(),
            p.filter_complex,
            "ffmpeg must read the same graph, byte for byte"
        );
    }

    /// The guardrail. Animated transforms lower to one span per frame, so the
    /// graph grows with the *frame count*: a 2400-frame clip compiles to a
    /// filtergraph past 43k characters, and Windows cannot put that on a
    /// command line. A 43-clip, 4878-frame film died here with os error 206
    /// while POSIX `execve`, at a 2MB cap, never noticed.
    #[test]
    fn a_long_animated_film_still_compiles_a_spawnable_command_line() {
        let w = Scratch::new("long");
        let frames = 2400;
        let mut c = clip_with_motion(
            "c1",
            "a",
            0,
            frames,
            scale_motion(&[(0, 1.0), (frames, 1.5)]),
        );
        c.intent = Some("t".into());
        let f = film_with(vec![c], vec![asset("a", 120.0, true)]);
        let p = plan(&f, Path::new("."), Path::new("out.mp4"), w.path()).unwrap();

        assert_eq!(
            p.total_frames.0, frames,
            "every frame is still rendered, and each is its own value on the curve"
        );
        // The graph grows with the frame count, because the lowering is one
        // chain per frame. That is the cost uild_passes bounds by splitting
        // the render, and it is also why the graph cannot ride on the command
        // line: past 32,767 characters CreateProcess fails with "the file name
        // or extension is too long" (os error 206), naming nothing useful.
        assert!(
            p.filter_complex.len() > CMDLINE_LIMIT,
            "the graph must actually exceed the limit or this proves nothing: {} chars",
            p.filter_complex.len()
        );

        let argv = p.args.iter().map(String::len).sum::<usize>();
        assert!(
            argv < CMDLINE_LIMIT / 4,
            "argv is {argv} chars against a {CMDLINE_LIMIT} limit:\n{}",
            p.command_line()
        );
    }

    /// The file is written while the plan is built, because `plan` is a
    /// command in its own right and `run` needs the graph on disk before it
    /// starts ffmpeg. Removing it is the caller's, not the plan's: a plan is a
    /// value that outlives the call that built it, so it cannot decide when
    /// the command line it printed stopped being runnable.
    #[test]
    fn the_scratch_graph_is_the_callers_to_drop() {
        let w = Scratch::new("life");
        let f = film_with(vec![clip("c1", "a", 0, 48)], vec![asset("a", 10.0, true)]);
        let p = plan(&f, Path::new("."), Path::new("out.mp4"), w.path()).unwrap();
        assert!(p.filter_script.is_file());

        // Moving the graph off argv must not move it out of the report: this
        // is where `plan --json` is read to see what was compiled.
        let json = p.to_json();
        assert_eq!(json["filter_complex"], p.filter_complex);
        assert_eq!(json["filter_script"], p.filter_script.display().to_string());

        p.remove_script();
        assert!(
            !p.filter_script.exists(),
            "the scratch graph outlived the plan that owned it"
        );
    }

    // ---- sound-only tracks
    //
    // An audio track's clips used to leave no trace in the graph. The IR took
    // them, `validate` accepted them (E018 even checks the asset really has
    // sound), and the delivered file came out without them -- a field that
    // reaches the IR and changes nothing downstream is SPEC C2 violated, and
    // the same defect as the per-caption styles that were parsed and ignored.

    /// A silent slideshow with one narration bed laid over it at `bed_at`.
    fn silent_film_with_bed(bed_at: i64) -> Film {
        let mut f = film_with(vec![clip("c1", "v", 0, 48)], vec![asset("v", 10.0, false)]);
        f.assets.push(asset("vo", 10.0, true));
        f.tracks.push(Track {
            id: "A1".into(),
            kind: TrackKind::Audio,
            muted: false,
            clips: vec![clip("vo1", "vo", bed_at, 24)],
        });
        f
    }

    fn graph_of(f: &Film) -> String {
        plan(f, Path::new("."), Path::new("out.mp4"), &tmp())
            .unwrap()
            .filter_complex
    }

    #[test]
    fn a_sound_only_track_reaches_the_graph_instead_of_being_dropped() {
        let g = graph_of(&silent_film_with_bed(48));
        assert!(
            g.contains("[1:a]atrim=start=0.000000:end=1.000000"),
            "the bed was never read off its input: {g}"
        );
        assert!(
            g.contains("adelay=delays=2000:all=1[ab0]"),
            "the bed is not placed on the timeline: {g}"
        );
        // Two inputs, not one: the programme's own audio is the silent stream
        // the silent asset contributed, and the bed is mixed under it.
        assert!(
            g.contains(
                "[a0][ab0]amix=inputs=2:duration=longest:dropout_transition=0:\
                 normalize=0[amixed]"
            ),
            "the bed is never mixed with the programme: {g}"
        );
        assert!(g.contains("anullsrc=r=48000:cl=stereo"), "{g}");
    }

    #[test]
    fn the_mix_counts_every_bed_and_not_just_the_first() {
        // Two beds on two tracks: overlapping clips on one track are E023, and
        // a narration over a music bed is two tracks in any case.
        let mut f = silent_film_with_bed(0);
        f.tracks.push(Track {
            id: "A2".into(),
            kind: TrackKind::Audio,
            muted: false,
            clips: vec![clip("vo2", "vo", 12, 24)],
        });
        let g = graph_of(&f);
        assert!(g.contains("adelay=delays=0:all=1[ab0]"), "{g}");
        assert!(g.contains("adelay=delays=500:all=1[ab1]"), "{g}");
        assert!(
            g.contains("amix=inputs=3:"),
            "one programme plus two beds is three inputs: {g}"
        );
    }

    #[test]
    fn a_beds_position_is_exact_and_comes_from_its_own_at() {
        // 24fps: frame 12 is 500ms, frame 48 is 2000ms. The value is a whole
        // number of milliseconds because it is derived on i64, not through
        // f64 -- a filter argument carrying a rounded float is a placement off
        // by a fraction of a millisecond nobody asked for (SPEC C1).
        let mut seen: Vec<String> = Vec::new();
        for at in [0, 12, 48, 97] {
            let g = graph_of(&silent_film_with_bed(at));
            let want = delay_millis(at, FPS);
            let chain = g
                .split(';')
                .find(|s| s.contains("adelay="))
                .unwrap_or_else(|| panic!("no adelay for a bed at frame {at}:\n{g}"))
                .to_string();
            assert!(
                chain.contains(&format!("adelay=delays={want}:all=1")),
                "frame {at} should sit at {want}ms, got: {chain}"
            );
            seen.push(chain);
        }
        seen.sort();
        seen.dedup();
        assert_eq!(
            seen.len(),
            4,
            "two positions must not compile alike: {seen:?}"
        );

        // And the arithmetic on its own, so a wrong rate cannot hide behind a
        // fixture that happens to divide evenly.
        assert_eq!(delay_millis(0, FPS), 0);
        assert_eq!(delay_millis(12, FPS), 500);
        assert_eq!(delay_millis(48, FPS), 2000);
        assert_eq!(delay_millis(1, FPS), 42, "41.67ms rounds, never truncates");
        assert_eq!(delay_millis(-5, FPS), 0, "before the programme is the head");
        // 24 frames of 23.976 is 1001ms, not 1000 and not 999.
        let ntsc = Fps::new(24000, 1001).unwrap();
        assert_eq!(delay_millis(24, ntsc), 1001);
    }

    #[test]
    fn a_bed_brings_its_own_rate_gain_and_fades() {
        // The bed is 24 source frames -- 1.0s -- at 2x, so it occupies 0.5s of
        // the programme, and the out-fade has to start 0.4s before *that* ends
        // rather than 0.4s before the source range does.
        let mut f = silent_film_with_bed(0);
        f.tracks[1].clips[0].speed = 2.0;
        f.tracks[1].clips[0].filters = vec![
            Filter::Volume { gain_db: -3.0 },
            Filter::AudioFade {
                in_secs: Some(0.2),
                out_secs: Some(0.4),
            },
        ];
        let g = graph_of(&f);
        for want in [
            "atempo=2.000000000",
            "volume=-3dB",
            "afade=t=in:st=0:d=0.200000",
            "afade=t=out:st=0.100000:d=0.400000",
        ] {
            assert!(g.contains(want), "a bed lost {want}: {g}");
        }
    }

    #[test]
    fn a_bed_alone_is_enough_to_make_the_film_not_silent() {
        // The `loudnorm` bypass asks whether the *programme* has sound. A
        // slideshow with a narrator over it is silent and loud at the same
        // time, and asking only about the picture segments is how a narrated
        // film ends up unnormalised while the report claims the target.
        let g = graph_of(&silent_film_with_bed(0));
        assert!(
            g.contains("anullsrc"),
            "the fixture must be a silent film: {g}"
        );
        assert!(
            g.contains("loudnorm=I=-14"),
            "a narrated slideshow still needs its loudness target: {g}"
        );
    }

    #[test]
    fn an_animated_rate_on_a_bed_is_refused_rather_than_guessed() {
        // The picture path lowers an animated rate into one span per keyframe.
        // Sound has no such lowering, and reading the curve's mean would place
        // the clip at the wrong length while reporting success.
        let mut f = silent_film_with_bed(0);
        f.tracks[1].clips[0].speed_curve = Some(film_ir::Speed {
            curve: linear_curve(&[(0, 1.0), (24, 2.0)]),
        });
        assert!(matches!(
            plan(&f, Path::new("."), Path::new("out.mp4"), &tmp()),
            Err(RenderError::Unimplemented(_))
        ));
    }

    /// The A/B guardrail, and the reason every test above is allowed to add
    /// filters: a film that says nothing about sound must compile to the graph
    /// it compiled to before beds existed.
    ///
    /// The expected string is the pre-change graph, captured from the binary
    /// built before this fix and confirmed by rendering the same film with
    /// both binaries: identical SHA-256, byte for byte.
    #[test]
    fn a_late_bed_is_not_turned_up_because_the_early_ones_ended() {
        // The defect this guards is a 27 dB ramp that no test of the emitted
        // *strings* could ever have caught, and that `loudnorm` was blamed for.
        //
        // `amix` averages by default over the inputs that are active *right
        // now*. `adelay` makes each bed active at its own `at` and inactive
        // once its content ends, so on a programme of N beds the divisor walks
        // N, N-1, ... 1 as the film plays, and the last bed lands 20*log10(N)
        // dB above the first. Measured at 37.9 dB on a 258s film with 19 beds.
        //
        // The fix is `normalize=0`: sum, do not average. Asserted on the
        // shape the reporter described -- three seconds of silence, then
        // speech -- because that is the arrangement where the divisor visibly
        // changes and the ramp is at its worst.
        let mut f = film_with(vec![clip("c1", "v", 0, 216)], vec![asset("v", 9.0, false)]);
        // First bed under the silence, later beds spread across the speech.
        f.assets.push(asset("vo", 10.0, true));
        f.tracks.push(Track {
            id: "A1".into(),
            kind: TrackKind::Audio,
            muted: false,
            clips: vec![
                clip("vo1", "vo", 0, 48),
                clip("vo2", "vo", 96, 48),
                clip("vo3", "vo", 168, 48),
            ],
        });
        let g = graph_of(&f);

        // Every bed is delayed onto the timeline, so the active input count
        // really does fall as the film plays.
        for (n, ms) in [(0, 0), (1, 4000), (2, 7000)] {
            assert!(
                g.contains(&format!("adelay=delays={ms}:all=1[ab{n}]")),
                "bed {n} is not placed: {g}"
            );
        }
        assert!(
            g.contains("amix=inputs=4:duration=longest:dropout_transition=0:normalize=0[amixed]"),
            "the mix must sum, not average over however many beds are still \
             running, or the last bed lands 20*log10(4) = 12 dB above the first: {g}"
        );
        // The bug this replaces would reintroduce itself quietly as a bare
        // `dropout_transition=0[amixed]`, so name what must never come back.
        assert!(
            !g.contains("dropout_transition=0[amixed]"),
            "amix is averaging again: {g}"
        );
    }

    /// A bed's level must not depend on where it sits in the programme.
    ///
    /// This is the invariant the ramp broke, stated as a property rather than
    /// as a string: with `normalize=0` every bed enters the sum at weight 1,
    /// so the graph contains no expression anywhere that divides a bed by a
    /// count that changes with time.
    #[test]
    fn no_bed_is_scaled_by_a_count_that_changes_during_the_programme() {
        let mut f = film_with(vec![clip("c1", "v", 0, 48)], vec![asset("v", 10.0, false)]);
        f.assets.push(asset("vo", 10.0, true));
        f.tracks.push(Track {
            id: "A1".into(),
            kind: TrackKind::Audio,
            muted: false,
            clips: (0..6)
                .map(|k| clip(&format!("vo{k}"), "vo", k * 24, 24))
                .collect(),
        });
        let g = graph_of(&f);
        let mix = g
            .split(';')
            .find(|s| s.contains("amix="))
            .unwrap_or_else(|| panic!("no mix in {g}"));
        assert_eq!(
            mix.matches("volume").count(),
            0,
            "a bed is being scaled by something time-varying: {mix}"
        );
        assert!(
            mix.contains("normalize=0"),
            "the mix averages over live inputs instead of summing: {mix}"
        );
    }

    #[test]
    fn a_film_with_no_bed_compiles_to_the_graph_it_always_did() {
        let f = film_with(vec![clip("c1", "a", 0, 48)], vec![asset("a", 10.0, true)]);
        let g = graph_of(&f);
        assert_eq!(
            g,
            concat!(
                "[0:v]trim=start=0.000000:end=2.000000,setpts=PTS-STARTPTS,fps=24,",
                "scale=1920:1080:force_original_aspect_ratio=decrease,",
                "pad=1920:1080:(ow-iw)/2:(oh-ih)/2:color=black,setsar=1,format=yuv420p[v0];",
                "[0:a]atrim=start=0.000000:end=2.000000,asetpts=PTS-STARTPTS,",
                "atempo=1.000000000,aresample=48000:async=1,",
                "aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo[a0];",
                "[a0]loudnorm=I=-14:TP=-1:LRA=7[afinal];",
                "[v0]format=yuv420p[vdout];[afinal]aresample=48000:async=1[adout]"
            )
        );

        // And the two ways a track can carry nothing at all. An empty track and
        // a muted one are the same film to the renderer; if either reached the
        // graph it would change the bytes of every existing render.
        for (what, muted, clips) in [
            ("an empty audio track", false, vec![]),
            ("a muted audio track", true, vec![clip("vo1", "vo", 0, 24)]),
        ] {
            let mut v = f.clone();
            v.assets.push(asset("vo", 10.0, true));
            v.tracks.push(Track {
                id: "A1".into(),
                kind: TrackKind::Audio,
                muted,
                clips,
            });
            assert_eq!(graph_of(&v), g, "{what} changed the graph");
        }
    }
}
