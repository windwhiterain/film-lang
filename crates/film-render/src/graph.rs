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
    CaptionBody, Clip, Film, Filter, Frame, Fps, TrackKind, Transition, validate,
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
    pub has_audio: bool,
    /// Seconds on the timeline *before* any transition is subtracted.
    pub duration: f64,
    /// `Some((xfade_kind, seconds))` when this clip blends in from the previous.
    pub blend: Option<(String, f64)>,
    /// Clip-local fade up from black. Costs no overlap, unlike `blend`.
    pub fade_in: Option<f64>,
    pub filters: Vec<Filter>,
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
        Filter::ColorAdjust { brightness, contrast, saturation, gamma } => {
            let parts: Vec<String> = [
                brightness.map(|v| format!("brightness={v}")),
                contrast.map(|v| format!("contrast={v}")),
                saturation.map(|v| format!("saturation={v}")),
                gamma.map(|v| format!("gamma={v}")),
            ]
            .into_iter()
            .flatten()
            .collect();
            if parts.is_empty() { None } else { Some(format!("eq={}", parts.join(":"))) }
        }
        Filter::Crop { w, h, x, y } => Some(format!("crop={w}:{h}:{x}:{y}")),
        Filter::Scale { w, h } => Some(format!("scale={w}:{h}")),
        Filter::Rotate { degrees } => Some(format!("rotate={degrees}")),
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
            if parts.is_empty() { None } else { Some(parts.join(",")) }
        }
        _ => None,
    }
}

struct Built {
    inputs: Vec<PathBuf>,
    filter_complex: String,
    ass: Option<PathBuf>,
    total_frames: Frame,
    duration_secs: f64,
    segments: Vec<Segment>,
    warnings: Vec<String>,
    vout: String,
    aout: String,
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
                let full = if p.is_absolute() { p.to_path_buf() } else { root.join(p) };
                let k = inputs.len();
                inputs.push(full);
                input_of.push((clip.asset.clone(), k));
                k
            }
        };

        let src_in = asset.media.fps.frames_to_seconds(clip.src_in.0);
        let src_out = asset.media.fps.frames_to_seconds(clip.src_out.0);
        let duration = ((src_out - src_in) / clip.speed.max(f64::EPSILON)).max(0.0);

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
            has_audio: asset.media.has_audio.unwrap_or(false),
            duration,
            blend,
            fade_in,
            filters: clip.filters.clone(),
        });
    }

    // ---- per-segment chains
    for (i, seg) in segments.iter().enumerate() {
        // Read from the resolved input, not from `i`. Two clips may share one
        // asset, in which case they share one `-i`, and the segment ordinal
        // would point past the end of the input list. ffmpeg splits the stream
        // itself when two chains consume the same label, so sharing is free.
        let k = seg.input;
        let mut v = format!(
            "[{k}:v]trim=start={:.6}:end={:.6},setpts=PTS-STARTPTS,fps={fps_str},\
             scale={w}:{h}:force_original_aspect_ratio=decrease,\
             pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=black,setsar=1,format=yuv420p",
            seg.src_in, seg.src_out
        );
        for f in &seg.filters {
            if let Some(c) = video_filter(f) {
                v.push(',');
                v.push_str(&c);
            }
        }
        if let Some(d) = seg.fade_in {
            v.push_str(&format!(",fade=t=in:st=0:d={d:.6}:color=black"));
        }
        v.push_str(&format!("[v{i}]"));
        parts.push(v);

        if seg.has_audio {
            let mut a = format!(
                "[{k}:a]atrim=start={:.6}:end={:.6},asetpts=PTS-STARTPTS,\
                 aresample=48000:async=1,\
                 aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo",
                seg.src_in, seg.src_out
            );
            for f in &seg.filters {
                if let Some(c) = audio_filter(f, seg.duration) {
                    a.push(',');
                    a.push_str(&c);
                }
            }
            if let Some(d) = seg.fade_in {
                a.push_str(&format!(",afade=t=in:st=0:d={d:.6}"));
            }
            a.push_str(&format!("[a{i}]"));
            parts.push(a);
        } else {
            // A silent asset still needs an audio stream, or the audio chain
            // falls behind the picture and the cut drifts out of sync.
            parts.push(format!(
                "anullsrc=r=48000:cl=stereo,atrim=duration={:.6},asetpts=PTS-STARTPTS,\
                 aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo[a{i}]",
                seg.duration
            ));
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
                    parts.push(format!("[{ac}][a{i}]acrossfade=d={d:.6}:c1=tri:c2=tri[{na}]"));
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
    let t = &film.audio;
    parts.push(format!(
        "[{acur}]loudnorm=I={}:TP={}:LRA={}[afinal]",
        t.integrated_lufs, t.true_peak_db, t.loudness_range
    ));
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
pub fn plan(
    film: &Film,
    root: &Path,
    out: &Path,
    workdir: &Path,
) -> Result<RenderPlan, RenderError> {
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
        vec!["-rc".into(), "cqp".into(), "-qp_i".into(), q.clone(), "-qp_p".into(), q]
    } else {
        vec!["-crf".into(), q]
    }
}

fn assemble(film: &Film, out: &Path, b: Built) -> RenderPlan {
    let mut args: Vec<String> = vec!["-hide_banner".into(), "-nostats".into(), "-y".into()];
    for inp in &b.inputs {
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
                None => "\nNo working encoder of the same codec was found on this machine."
                    .to_string(),
            });
            if !peers.is_empty() {
                message.push_str(&format!("\nOther encoders of this codec, listed by ffmpeg: {}.",
                    peers.join(", ")));
            }
            message.push_str(
                "\nSwitch with a patch: {\"output\": {\"encoder\": \"<name>\"}}",
            );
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
        f.tracks.push(Track { id: "V1".into(), kind: TrackKind::Video, muted: false, clips });
        f
    }

    fn tmp() -> PathBuf { std::env::temp_dir().join("film-render-test") }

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
        assert!(!qsv.contains(&"p5".to_string()), "QSV aborts on a pN preset: {qsv:?}");
        assert_eq!(qsv, vec!["-global_quality".to_string(), "18".to_string()]);

        let x264 = quality_args("libx264", 18);
        assert!(!x264.contains(&"p5".to_string()), "x264 rejects a pN preset: {x264:?}");
        assert_eq!(x264, vec!["-crf".to_string(), "18".to_string()]);

        let amf = quality_args("h264_amf", 18);
        assert!(amf.contains(&"cqp".to_string()), "AMF takes a constant QP: {amf:?}");
    }

    #[test]
    fn the_quality_flags_actually_reach_the_command_line() {
        let mut f = two_clips();
        f.output.encoder = Some("h264_qsv".into());
        let cmd = plan(&f, &tmp(), &tmp().join("o.mp4"), &tmp()).unwrap().command_line();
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
            vec![clip("c1", "a", 0, 240), clip("c2", "b", 240, 240), clip("c3", "a", 480, 240)],
            vec![asset("a", 30.0, true), asset("b", 30.0, true)],
        );
        let p = plan(&f, &tmp(), &tmp().join("o.mp4"), &tmp()).unwrap();
        assert_eq!(p.inputs.len(), 2, "one -i per distinct asset: {:?}", p.inputs);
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
        assert!(cmd.contains("format=yuv420p[vdout]"), "no chroma conformance: {cmd}");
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
        assert!(p.filter_complex.contains("concat=n=2:v=1:a=1"), "{}", p.filter_complex);
        assert!(!p.filter_complex.contains("xfade"), "a hard cut must not xfade");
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
        assert!(p.filter_complex.contains("xfade=transition=fade:duration=1.000000"));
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
            vec![clip("c1", "a", 0, 240), clip("c2", "a", 228, 240), clip("c3", "a", 468, 240)],
            vec![asset("a", 30.0, true)],
        );
        f.tracks[0].clips[1].transition_in = Some(Transition::Dissolve { frames: Frame(12) });
        let p = plan(&f, &tmp(), &tmp().join("o.mp4"), &tmp()).unwrap();
        assert!(p.filter_complex.contains("xfade"), "c1->c2 blends");
        assert!(p.filter_complex.contains("concat=n=2:v=1:a=0"), "c2->c3 is a hard cut");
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
        f.tracks[0].clips[0]
            .filters
            .push(Filter::AudioFade { in_secs: None, out_secs: Some(1.0) });
        let p = plan(&f, &tmp(), &tmp().join("o.mp4"), &tmp()).unwrap();
        // 10s clip, 1s out-fade => st=9
        assert!(p.filter_complex.contains("afade=t=out:st=9.000000:d=1.000000"), "{}", p.filter_complex);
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
        assert!(p.warnings.iter().any(|w| w.contains("first on the track")), "{:?}", p.warnings);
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
                caption: Some(CaptionBody { text: "标题".into(), style: None }),
                asset: String::new(),
                src_in: Frame(0),
                src_out: Frame(48),
                at: Frame(0),
                ..clip("t1", "", 0, 0)
            }],
        });
        let p = plan(&f, &tmp(), &tmp().join("o.mp4"), &tmp()).unwrap();
        assert!(p.ass.is_some());
        assert!(p.filter_complex.contains("subtitles=filename="), "{}", p.filter_complex);
    }

    #[test]
    fn window_paths_survive_filter_escaping() {
        assert_eq!(escape_filter_path(Path::new(r"C:\a b\t.ass")), r"C\:/a b/t.ass");
    }
}

