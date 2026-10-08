//! Command implementations.

use crate::out::{CliError, Out};
use crate::plan_report;
use crate::preview;
use crate::project;
use clap::Args;
use film_gate::{GateOptions, profile_by_name};
use film_ir::{
    Asset, AudioTarget, CaptionBody, CaptionPosition, CaptionStyle, Clip, Filter, Fps, Frame,
    Rights, Shot, Track, TrackKind, Transition, schema::schema_with_notes,
};
use film_media::{SheetMode, SheetOptions};
use serde_json::json;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------- helpers

/// Parse a time in whichever frame rate this field is counted in.
pub(crate) fn t(raw: &str, fps: Fps, what: &str) -> Result<Frame, CliError> {
    film_ir::parse_time(raw, fps).map_err(|e| {
        CliError::Usage(format!(
            "could not read {what} `{raw}`: {e}\n\
             Accepted: `1200` (frames), `12.5s`, or `00:01:12:08` at {fps} fps."
        ))
    })
}

fn fps_of(raw: &str) -> Result<Fps, CliError> {
    raw.parse::<Fps>().map_err(|e| {
        CliError::Usage(format!(
            "bad frame rate `{raw}`: {e}\nUse 24, 25, 30, or an NTSC rational like 24000/1001."
        ))
    })
}

fn default_out(name: &str) -> PathBuf {
    PathBuf::from("out").join(name)
}

// ---------------------------------------------------------------- args

#[derive(Args)]
pub struct PlainArgs {}

/// Emit a minimal IR that already passes `check`.
#[derive(Args)]
pub struct SkeletonArgs {
    /// Project name.
    #[arg(long, default_value = "reel")]
    name: String,
    #[arg(long, default_value = "24")]
    fps: String,
    #[arg(long, default_value_t = 1920)]
    width: u32,
    #[arg(long, default_value_t = 1080)]
    height: u32,
    /// `auto` picks the first H.264 encoder that actually opens here, so the
    /// generated film can be rendered on this machine without an edit.
    #[arg(long, default_value = "auto")]
    encoder: String,
    /// Probed source media, registered as asset `a1` with one clip. This is
    /// what makes the skeleton valid rather than merely shaped right.
    #[arg(long)]
    asset: Option<PathBuf>,
    #[arg(long, default_value = "a1")]
    id: String,
    /// Seconds of the source to include. Clamped to the media length.
    #[arg(long, default_value_t = 5.0)]
    seconds: f64,
    /// Also write the film to this path.
    #[arg(long)]
    out: Option<PathBuf>,
}

/// Validate a film file and project what it will produce.
#[derive(Args)]
pub struct CheckArgs {
    /// The IR to check. Defaults to `--path`.
    ir: Option<PathBuf>,
}

/// Apply a JSON patch atomically.
#[derive(Args)]
pub struct PatchArgs {
    /// The patch document. `null` for an id removes it.
    patch: PathBuf,
    /// The IR to patch. Defaults to `--path`.
    #[arg(long)]
    ir: Option<PathBuf>,
    /// Write to this path instead of patching in place.
    #[arg(long)]
    out: Option<PathBuf>,
}

/// The whole pipeline in one verb.
#[derive(Args)]
pub struct RunArgs {
    /// The IR to run. Defaults to `--path`.
    ir: Option<PathBuf>,
    #[arg(long)]
    output: Option<PathBuf>,
    /// Stop after the plan, but do not invoke ffmpeg at all.
    #[arg(long, default_value_t = false)]
    plan_only: bool,
    /// Platform profile for the caption and loudness gates.
    #[arg(long)]
    profile: Option<String>,
    /// Comma-separated subset of gates.
    #[arg(long)]
    only: Option<String>,
    /// Render but do not gate.
    #[arg(long, default_value_t = false)]
    skip_gate: bool,
    /// JSON file of gate thresholds, merged over the defaults. Unknown keys
    /// are an error: a silently ignored threshold is a gate that did not run.
    #[arg(long)]
    gate_config: Option<PathBuf>,
}

#[derive(Args)]
pub struct SchemaArgs {
    /// Also write the schema to this file.
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(Args)]
pub struct DiffArgs {
    a: PathBuf,
    b: PathBuf,
}

#[derive(Args)]
pub struct GateArgs {
    /// The rendered file to inspect.
    #[arg(long)]
    output: Option<PathBuf>,
    /// Platform profile: broadcast, tiktok, douyin, youtube, bilibili, master.
    #[arg(long, default_value = "master")]
    profile: String,
    /// Comma-separated subset of gates to run.
    #[arg(long)]
    only: Option<String>,
    /// Treat a marginal caption safe-area breach as an error.
    #[arg(long)]
    strict: bool,
    /// JSON file of gate thresholds, merged over the defaults. Unknown keys
    /// are an error: a silently ignored threshold is a gate that did not run.
    #[arg(long)]
    gate_config: Option<PathBuf>,
    /// The timeline frame the file's first frame carries.
    ///
    /// A file is not the programme: `film-lang look draft` renders a range, and
    /// the gates read positions from the start of the file they are given. Pass
    /// the `frame_origin` that payload prints and every finding is reported in
    /// programme time, with the arithmetic done here rather than by whoever
    /// reads it.
    ///
    /// A whole number of frames, and nothing else. No timecode, no seconds: this
    /// value's origin is a number another command just printed, and a second
    /// syntax for a copied number is a second way to be quietly wrong. Time is
    /// integer frames throughout the IR (SPEC C1).
    //
    // `allow_hyphen_values` is so that `--frame-origin -1` is read as a value and
    // refused for being out of domain, rather than by clap as an unknown flag
    // called `-1` — a refusal that names the thing that was typed wrong.
    #[arg(long, value_name = "FRAMES", allow_hyphen_values = true)]
    frame_origin: Option<i64>,
}

// ---------------------------------------------------------------- top level

pub fn schema(a: &SchemaArgs, out: &Out) -> Result<(), CliError> {
    let v = schema_with_notes();
    if let Some(p) = &a.out {
        std::fs::write(p, serde_json::to_string_pretty(&v)?)?;
    }
    out.ok(
        match &a.out {
            Some(path) => format!("schema written to `{}`", path.display()),
            None => "film-lang IR schema (frames are the only time unit)".to_string(),
        },
        v,
    );
    Ok(())
}

pub fn show(path: &Path, out: &Out) -> Result<(), CliError> {
    let f = project::load(path)?;
    let tc = f.total_frames().timecode(f.meta.fps);
    let lines = format!(
        "{} — {}\n{} fps, {}x{}, {} frames ({})\n{} asset(s), {} track(s)",
        f.meta.name,
        path.display(),
        f.meta.fps,
        f.meta.width,
        f.meta.height,
        f.total_frames().0,
        tc,
        f.assets.len(),
        f.tracks.len()
    );
    out.ok(lines, f);
    Ok(())
}

pub fn validate(path: &Path, out: &Out) -> Result<(), CliError> {
    let f = project::load(path)?;
    let r = film_ir::validate(&f);
    let payload = json!({
        "ok": r.ok(),
        "error_count": r.error_count,
        "warning_count": r.warning_count,
        "issues": r.issues,
    });
    if r.ok() {
        out.ok(
            if r.warning_count == 0 {
                "valid".to_string()
            } else {
                format!("valid, with {} warning(s)\n{}", r.warning_count, r.render())
            },
            payload,
        );
        Ok(())
    } else {
        // A failed validation is a result. Report it, and let the exit code
        // carry the verdict so a pipeline can branch without parsing prose.
        let e = CliError::Reported(
            "validate",
            format!("{} error(s) in the film", r.error_count),
        );
        out.verdict(
            r.render(),
            json!({
                "phase": "validate",
                "error_count": r.error_count,
                "warning_count": r.warning_count,
                "issues": r.issues,
            }),
            &e,
        );
        Err(e)
    }
}

pub fn diff(a: &DiffArgs, out: &Out) -> Result<(), CliError> {
    let fa = film_ir::Film::from_json(&project::read_document(&a.a)?)?;
    let fb = film_ir::Film::from_json(&project::read_document(&a.b)?)?;

    let mut added: Vec<String> = Vec::new();
    let mut removed: Vec<String> = Vec::new();
    let mut changed: Vec<serde_json::Value> = Vec::new();

    for t in &fb.tracks {
        for c in &t.clips {
            if fa.find_clip(&c.id).is_none() {
                added.push(c.id.clone());
            }
        }
    }
    for t in &fa.tracks {
        for c in &t.clips {
            if fb.find_clip(&c.id).is_none() {
                removed.push(c.id.clone());
            }
        }
    }
    for t in &fa.tracks {
        for c in &t.clips {
            let Some((_, other)) = fb.find_clip(&c.id) else {
                continue;
            };
            let mut fields = Vec::new();
            if c.src_in != other.src_in || c.src_out != other.src_out {
                fields.push(format!(
                    "source {}..{} -> {}..{}",
                    c.src_in, c.src_out, other.src_in, other.src_out
                ));
            }
            if c.at != other.at {
                fields.push(format!("position {} -> {}", c.at, other.at));
            }
            if c.transition_in != other.transition_in {
                fields.push(format!(
                    "transition {:?} -> {:?}",
                    c.transition_in, other.transition_in
                ));
            }
            if c.speed != other.speed || c.speed_curve != other.speed_curve {
                fields.push(format!("speed {} -> {}", c.speed, other.speed));
            }
            if c.intent != other.intent {
                fields.push("intent changed".to_string());
            }
            if !fields.is_empty() {
                changed.push(json!({"clip": c.id, "fields": fields}));
            }
        }
    }

    let summary = format!(
        "{} added, {} removed, {} changed",
        added.len(),
        removed.len(),
        changed.len()
    );
    let mut human = summary.clone();
    if !added.is_empty() {
        human.push_str(&format!("\n  + {}", added.join(", ")));
    }
    if !removed.is_empty() {
        human.push_str(&format!("\n  - {}", removed.join(", ")));
    }
    for c in &changed {
        human.push_str(&format!(
            "\n  ~ {}: {}",
            c["clip"].as_str().unwrap_or(""),
            c["fields"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|v| v.as_str().unwrap_or("").to_string())
                        .collect::<Vec<_>>()
                        .join("; ")
                })
                .unwrap_or_default()
        ));
    }

    out.ok(
        human,
        json!({"added": added, "removed": removed, "changed": changed, "summary": summary}),
    );
    Ok(())
}

// ---------------------------------------------------------------- the primary loop

/// Emit a film that already passes `check`.
///
/// Agents fill in a template far more reliably than they author a document
/// from nothing, and a skeleton that *validates* means the first error an agent
/// sees is about its own edit, not about a field it forgot to include.
/// The first H.264 encoder that actually opens on this machine.
///
/// A hardcoded default of `h264_nvenc` hands every user a film that cannot be
/// rendered on any machine with a stale or missing NVIDIA driver — the first
/// thing they try fails, and the failure is about hardware, not their edit.
/// Hardware first, because it is worth roughly an order of magnitude of
/// encode time when it is genuinely there. Asked once, at setup; the cost is a
/// handful of ffmpeg spawns.
fn default_encoder() -> String {
    const PREFERRED: [&str; 5] = [
        "h264_nvenc",
        "h264_qsv",
        "h264_amf",
        "h264_vulkan",
        "libx264",
    ];
    if let Ok(list) = film_media::available_encoders() {
        for cand in PREFERRED {
            let listed = list.iter().any(|a| a == cand);
            if listed && film_media::encoder_works(cand).unwrap_or(false) {
                return cand.to_string();
            }
        }
    }
    // ffmpeg missing or nothing verified: libx264 is the name most likely to
    // exist wherever ffmpeg does, and `run` will say so plainly if it does not.
    "libx264".to_string()
}

pub fn skeleton(a: &SkeletonArgs, out: &Out) -> Result<(), CliError> {
    let fps = fps_of(&a.fps)?;
    let mut film = film_ir::Film::new(&a.name, fps, a.width, a.height);
    let encoder = if a.encoder.eq_ignore_ascii_case("auto") {
        default_encoder()
    } else {
        a.encoder.clone()
    };
    film.output.encoder = if encoder.eq_ignore_ascii_case("none") {
        None
    } else {
        Some(encoder)
    };
    film.tracks.push(Track {
        id: "V1".into(),
        kind: TrackKind::Video,
        order: 0,
        muted: false,
        clips: vec![],
    });

    if let Some(src) = &a.asset {
        if !src.exists() {
            return Err(CliError::usage(format!("no such file: {}", src.display())));
        }
        let media = film_media::probe(src)?;
        if media.duration <= 0.0 {
            return Err(CliError::usage(format!(
                "`{}` probed to a zero duration; it is not usable media",
                src.display()
            )));
        }
        let want = a.seconds.max(0.0);
        let take = want.min(media.duration);
        let out_f = Frame(media.fps.seconds_to_frames(take));
        let stem = src
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| a.id.clone());

        film.assets.push(Asset {
            id: a.id.clone(),
            path: src.display().to_string().replace('\\', "/"),
            media: media.clone(),
            rights: None,
            shots: vec![],
            frames: None,
        });
        film.tracks[0].clips.push(Clip {
            id: "c1".into(),
            asset: a.id.clone(),
            src_in: Frame(0),
            src_out: out_f,
            at: Frame(0),
            speed: 1.0,
            speed_curve: None,
            opacity: 1.0,
            blend: film_ir::BlendMode::Normal,
            grade: None,
            pivot: None,
            transition_in: None,
            filters: vec![],
            caption: None,
            intent: Some(format!("REPLACE: why this shot is in the cut ({stem})")),
            evidence: None,
        });
    }

    let json_text = film.to_json()?;
    if let Some(p) = &a.out {
        if p.exists() {
            return Err(CliError::usage(format!("`{}` already exists", p.display())));
        }
        project::save_atomic(&film, p)?;
    }

    out.ok(
        format!(
            "{json_text}\n\n\
             ^ edit this. `intent` on every clip is what makes the cut reviewable later.\n\
             Then: film-lang check <file>  ->  film-lang run <file> --output out.mp4"
        ),
        film,
    );
    Ok(())
}

/// Validate and project. Never writes — this is the "look before you leap" step.
pub fn check(a: &CheckArgs, fallback: &Path, out: &Out) -> Result<(), CliError> {
    let ir = a.ir.clone().unwrap_or_else(|| fallback.to_path_buf());
    let film = load_strict(&ir)?;
    let report = film_ir::validate(&film);
    let cuts = film_media::cut_points(&film);
    let total = film.total_frames();

    let projection = json!({
        "ok": report.ok(),
        "ir": ir.display().to_string(),
        "assets": film.assets.len(),
        "tracks": film.tracks.iter().map(|t| json!({
            "id": t.id,
            "kind": t.kind.name(),
            "clips": t.clips.len(),
            "muted": t.muted,
        })).collect::<Vec<_>>(),
        "cuts": cuts.len(),
        "total_frames": total.0,
        "total_timecode": total.timecode(film.meta.fps),
        "duration_secs": film.meta.fps.frames_to_seconds(total.0),
        "loudness_target_lufs": film.audio.integrated_lufs,
        "issues": report.issues,
        "error_count": report.error_count,
        "warning_count": report.warning_count,
    });

    if report.ok() {
        let verdict = if report.warning_count == 0 {
            "no issues".to_string()
        } else {
            format!("{} warning(s)", report.warning_count)
        };
        out.ok(
            format!(
                "{} — {} clips, {} cut(s), {} frames ({}), {}\n{}",
                ir.display(),
                film.tracks.iter().map(|t| t.clips.len()).sum::<usize>(),
                cuts.len(),
                total.0,
                total.timecode(film.meta.fps),
                verdict,
                report.render()
            ),
            projection,
        );
        Ok(())
    } else {
        let e = CliError::Reported(
            "check",
            format!("{} error(s) in {}", report.error_count, ir.display()),
        );
        out.verdict(report.render(), projection, &e);
        Err(e)
    }
}

/// A JSON patch, keyed by id, with `null` meaning remove.
///
/// This is what keeps an agent from having to restate a 200-line film to change
/// one out-point — the single biggest source of transcription error in
/// hand-authored documents.
#[derive(serde::Deserialize)]
struct PatchDoc {
    #[serde(default)]
    meta: Option<serde_json::Value>,
    #[serde(default)]
    assets: Option<serde_json::Map<String, serde_json::Value>>,
    #[serde(default)]
    tracks: Option<serde_json::Map<String, serde_json::Value>>,
    #[serde(default)]
    audio: Option<serde_json::Value>,
    #[serde(default)]
    output: Option<serde_json::Value>,
}

pub fn patch(a: &PatchArgs, fallback: &Path, out: &Out) -> Result<(), CliError> {
    let ir = a.ir.clone().unwrap_or_else(|| fallback.to_path_buf());
    let dest = a.out.clone().unwrap_or_else(|| ir.clone());
    let mut film = load_strict(&ir)?;

    let raw = project::read_document(&a.patch)
        .map_err(|e| CliError::usage(format!("cannot read patch `{}`: {e}", a.patch.display())))?;
    let p: PatchDoc = serde_json::from_str(&raw).map_err(|e| {
        CliError::usage(format!(
            "`{}` is not a valid patch: {e}\n\
             Expected {{\"assets\": {{\"<id>\": {{...}}}}, \"tracks\": {{\"<trackId>\": {{\"clips\": {{...}}}}}}, \
             \"clips\": null removes an entry.",
            a.patch.display()
        ))
    })?;

    let mut changes: Vec<String> = Vec::new();

    if let Some(meta) = p.meta {
        if let Some(name) = meta.get("name").and_then(|v| v.as_str()) {
            film.meta.name = name.to_string();
        }
        if let Some(f) = meta.get("fps") {
            film.meta.fps = f
                .as_str()
                .ok_or_else(|| {
                    CliError::usage("meta.fps must be a string like \"24\" or \"24000/1001\"")
                })?
                .parse()
                .map_err(|e| CliError::usage(format!("meta.fps: {e}")))?;
        }
        changes.push("meta".into());
    }
    if let Some(v) = p.audio {
        let t: AudioTarget = film.audio.clone();
        let mut j = serde_json::to_value(&t)?;
        merge_into(&mut j, &v)?;
        film.audio = serde_json::from_value(j)?;
        changes.push("audio".into());
    }
    if let Some(v) = p.output {
        let o: film_ir::Output = film.output.clone();
        let mut j = serde_json::to_value(&o)?;
        merge_into(&mut j, &v)?;
        film.output = serde_json::from_value(j)?;
        changes.push("output".into());
    }

    if let Some(assets) = p.assets {
        for (id, body) in assets {
            if body.is_null() {
                film.assets.retain(|a| a.id != *id);
                changes.push(format!("asset {id}: removed"));
                continue;
            }
            let v = serde_json::to_value(&body)?;
            match film.assets.iter_mut().find(|a| a.id == id) {
                Some(existing) => {
                    let mut j = serde_json::to_value(&existing)?
                        .as_object()
                        .cloned()
                        .unwrap_or_default();
                    if let Some(incoming) = v.as_object() {
                        for (k, val) in incoming {
                            j.insert(k.clone(), val.clone());
                        }
                    }
                    *existing = serde_json::from_value(serde_json::Value::Object(j))?;
                    changes.push(format!("asset {id}: updated"));
                }
                None => {
                    // A new asset needs a real probe. Inventing `media` by hand
                    // is exactly the kind of guess that produces a broken
                    // render, so a patch may only introduce an asset by
                    // pointing at a file.
                    let probe = body
                        .get("probe")
                        .and_then(|v| v.as_str())
                        .map(PathBuf::from)
                        .ok_or_else(|| {
                            CliError::usage(format!(
                                "cannot add asset `{id}` from a patch: an asset needs probed \
                                 media.\nAdd `\"probe\": \"<path>\"` to this entry, or run \
                                 `film-lang asset add <path> --id {id}`."
                            ))
                        })?;
                    if !probe.exists() {
                        return Err(CliError::usage(format!(
                            "asset `{id}`: no such file to probe: {}",
                            probe.display()
                        )));
                    }
                    let media = film_media::probe(&probe)?;
                    if media.duration <= 0.0 {
                        return Err(CliError::usage(format!(
                            "asset `{id}`: {} probed to a zero duration",
                            probe.display()
                        )));
                    }
                    let root = project::root_of(fallback);
                    let mut obj = v.as_object().cloned().unwrap_or_default();
                    obj.remove("probe");
                    obj.insert("id".into(), json!(id));
                    obj.insert("path".into(), json!(project::relativize(&root, &probe)));
                    obj.insert("media".into(), serde_json::to_value(&media)?);
                    let asset: Asset = serde_json::from_value(serde_json::Value::Object(obj))
                        .map_err(|e| CliError::usage(format!("asset `{id}`: {e}")))?;
                    film.assets.push(asset);
                    changes.push(format!("asset {id}: probed and added"));
                }
            }
        }
    }

    if let Some(tracks) = p.tracks {
        for (tid, body) in tracks {
            if body.is_null() {
                film.tracks.retain(|t| t.id != *tid);
                changes.push(format!("track {tid}: removed"));
                continue;
            }
            let v = serde_json::to_value(&body)?;
            match film.tracks.iter_mut().find(|t| t.id == tid) {
                Some(existing) => {
                    if let Some(clips) = v.get("clips") {
                        patch_clips(existing, clips, &mut changes)?;
                    }
                    if let Some(k) = v.get("kind").and_then(|x| x.as_str()) {
                        existing.kind = match k {
                            "video" => TrackKind::Video,
                            "audio" => TrackKind::Audio,
                            "caption" => TrackKind::Caption,
                            other => {
                                return Err(CliError::usage(format!(
                                    "unknown track kind `{other}`"
                                )));
                            }
                        };
                    }
                    if let Some(m) = v.get("muted").and_then(|x| x.as_bool()) {
                        existing.muted = m;
                    }
                    changes.push(format!("track {tid}: updated"));
                }
                None => {
                    let kind = v.get("kind").and_then(|x| x.as_str()).unwrap_or("video");
                    let mut tr = Track {
                        id: tid.clone(),
                        kind: match kind {
                            "video" => TrackKind::Video,
                            "audio" => TrackKind::Audio,
                            "caption" => TrackKind::Caption,
                            other => {
                                return Err(CliError::usage(format!(
                                    "unknown track kind `{other}`"
                                )));
                            }
                        },
                        muted: v.get("muted").and_then(|x| x.as_bool()).unwrap_or(false),
                        // z-order is the document's to state, so a patch can set
                        // it. A negative or non-integer value is not an order.
                        order: v
                            .get("order")
                            .and_then(|x| x.as_u64())
                            .map(|n| n as usize)
                            .unwrap_or(0),
                        clips: vec![],
                    };
                    if let Some(clips) = v.get("clips") {
                        patch_clips(&mut tr, clips, &mut changes)?;
                    }
                    film.tracks.push(tr);
                    changes.push(format!("track {tid}: added"));
                }
            }
        }
    }

    for tr in film.tracks.iter_mut() {
        tr.clips.sort_by_key(|c| c.at.0);
    }

    // Validate before writing. A patch that produces an invalid film is
    // rejected with the full report, and the file on disk is untouched.
    let report = film_ir::validate(&film);
    if !report.ok() {
        let e = CliError::Rejected(format!(
            "the patch would leave the film invalid ({} error(s)); nothing was written\n{}",
            report.error_count,
            report.render()
        ));
        out.verdict(
            report.render(),
            json!({"phase": "patch", "error_count": report.error_count, "issues": report.issues, "applied": changes}),
            &e,
        );
        return Err(e);
    }

    project::save_atomic(&film, &dest)?;
    out.ok(
        format!(
            "patched {} -> {}\n  {}",
            a.patch.display(),
            dest.display(),
            changes.join("\n  ")
        ),
        json!({"ok": true, "ir": dest.display().to_string(), "applied": changes,
               "warning_count": report.warning_count, "issues": report.issues}),
    );
    Ok(())
}

/// Apply a clips object: keys are clip ids, `null` removes, an object merges.
fn patch_clips(
    track: &mut Track,
    clips: &serde_json::Value,
    changes: &mut Vec<String>,
) -> Result<(), CliError> {
    let map = clips
        .as_object()
        .ok_or_else(|| CliError::usage("`clips` must be an object keyed by clip id"))?;
    for (cid, body) in map {
        if body.is_null() {
            track.clips.retain(|c| &c.id != cid);
            changes.push(format!("clip {cid}: removed"));
            continue;
        }
        let v = serde_json::to_value(body)?;
        match track.clips.iter_mut().find(|c| &c.id == cid) {
            Some(existing) => {
                let mut j = serde_json::to_value(&existing)?
                    .as_object()
                    .cloned()
                    .unwrap_or_default();
                if let Some(incoming) = v.as_object() {
                    for (k, val) in incoming {
                        j.insert(k.clone(), val.clone());
                    }
                }
                *existing = serde_json::from_value(serde_json::Value::Object(j))
                    .map_err(|e| CliError::usage(format!("clip `{cid}`: {e}")))?;
                changes.push(format!("clip {cid}: updated"));
            }
            None => {
                let mut obj = v.as_object().cloned().unwrap_or_default();
                obj.insert("id".into(), json!(cid));
                let c: Clip = serde_json::from_value(serde_json::Value::Object(obj))
                    .map_err(|e| CliError::usage(format!("clip `{cid}`: {e}")))?;
                track.clips.push(c);
                changes.push(format!("clip {cid}: added"));
            }
        }
    }
    Ok(())
}

/// RFC 7386 merge: `null` removes a key, objects merge, everything else replaces.
fn merge_into(target: &mut serde_json::Value, patch: &serde_json::Value) -> Result<(), CliError> {
    match (target, patch) {
        (serde_json::Value::Object(t), serde_json::Value::Object(p)) => {
            for (k, v) in p {
                if v.is_null() {
                    t.remove(k);
                } else if let Some(sub) = t.get_mut(k) {
                    merge_into(sub, v)?;
                } else {
                    t.insert(k.clone(), v.clone());
                }
            }
            Ok(())
        }
        (t, p) => {
            *t = p.clone();
            Ok(())
        }
    }
}

/// Build gate options from the surface the CLI exposes.
///
/// One function for both `run` and `gate`, because the two construction sites
/// drifted once already: `gate` grew `--strict` and `run` never did, and every
/// threshold sat at `Default::default()` on both.
///
/// **Precedence: defaults, then the config file, then the flags.** A flag the
/// user typed wins over a document, and with no config file the result is
/// byte-for-byte what it was before config files existed. `--strict` is a
/// switch rather than a value, so it can only turn the setting on; turning it
/// off again is a job for the config file, which has both directions.
///
/// `frame_origin` is the one setting a config file cannot reach: it is a fact
/// about the file on disk rather than a threshold anyone tunes, and a threshold
/// file that carried it would be a place to get the same answer twice.
fn gate_options(
    profile_name: &str,
    gate_config: Option<&Path>,
    only: Option<&str>,
    strict: bool,
    frame_origin: Option<Frame>,
) -> Result<GateOptions, CliError> {
    let profile = profile_by_name(profile_name).ok_or_else(|| {
        CliError::usage(format!(
            "unknown profile `{profile_name}`. Available: {}",
            film_gate::PROFILES
                .iter()
                .map(|p| p.name)
                .collect::<Vec<_>>()
                .join(", ")
        ))
    })?;
    let mut opts = GateOptions {
        profile: *profile,
        ..Default::default()
    };

    if let Some(path) = gate_config {
        film_gate::GateConfig::apply_file(path, &mut opts).map_err(|e| {
            CliError::usage(format!(
                "{e}. A gate config may contain: {}",
                film_gate::GateConfig::FIELDS.join(", ")
            ))
        })?;
    }

    if let Some(origin) = frame_origin {
        if origin.0 < 0 {
            return Err(CliError::usage(format!(
                "`--frame-origin {}` is before the first frame of the programme.\n\
                 It is the timeline frame the gated file's *first* frame carries, so it \
                 cannot be negative. A whole-film render is 0, and `film-lang look draft` \
                 prints the number for a range.",
                origin.0
            )));
        }
        opts.frame_origin = origin;
    }

    if let Some(only) = only {
        let known = film_gate::all_gates();
        let list: Vec<String> = only
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        for g in &list {
            if !known.iter().any(|k| k.eq_ignore_ascii_case(g)) {
                return Err(CliError::usage(format!(
                    "unknown gate `{g}`. Available: {}",
                    known.join(", ")
                )));
            }
        }
        opts.run = list;
    }
    if strict {
        opts.strict_captions = true;
    }
    Ok(opts)
}

/// check -> plan -> render -> gate.
///
/// The four steps are unchanged; what is behind them is not. `run` compiles the
/// film with [`plan_report::compile`] (the same call `--plan-only` makes), asks
/// [`film_exec::render_to_file`] for the whole delivery range, and hands the
/// result to the gates.
pub fn run(a: &RunArgs, fallback: &Path, out: &Out) -> Result<(), CliError> {
    let ir = a.ir.clone().unwrap_or_else(|| fallback.to_path_buf());
    let film = load_strict(&ir)?;
    let root = project::root_of(&ir);
    let dest = a.output.clone().unwrap_or_else(|| default_out("final.mp4"));

    let report = film_ir::validate(&film);
    if !report.ok() {
        let e = CliError::Reported(
            "run:check",
            format!("{} error(s) in {}", report.error_count, ir.display()),
        );
        out.verdict(
            report.render(),
            json!({"phase": "check", "error_count": report.error_count, "issues": report.issues}),
            &e,
        );
        return Err(e);
    }

    let plan = plan_report::compile(&film)?;
    if a.plan_only {
        out.ok(
            format!(
                "{}\nnot rendered (--plan-only)",
                plan_report::plan_summary(&plan)
            ),
            json!({
                "ok": true,
                "phase": "plan",
                "rendered": false,
                "ir": ir.display().to_string(),
                "plan": plan_report::plan_json(&film, &plan),
            }),
        );
        return Ok(());
    }

    let view = cmd_view(&film, &plan, film_exec::Scale::FULL);
    let spec = encode_spec(&film, &view);
    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let done = match film_exec::render::render_to_file(
        &plan,
        &root,
        view,
        plan.delivery_range(),
        &dest,
        &spec,
        film_exec::DecodeConfig::default(),
    ) {
        Ok(done) => done,
        Err(e) => {
            // Without a stage this reports `null`, which is what a missing
            // ffmpeg and a bad argument both report — and they want opposite
            // responses. The render never produced a file, so saying so is the
            // one thing an agent needs from here.
            let cause = CliError::from(e);
            let e = CliError::Reported(
                "run:render",
                format!("the render did not produce `{}`: {cause}", dest.display()),
            );
            out.verdict(
                cause.to_string(),
                json!({
                    "phase": "render",
                    "rendered": false,
                    "ir": ir.display().to_string(),
                    "output": dest.display().to_string(),
                }),
                &e,
            );
            return Err(e);
        }
    };

    let mut rendered = json!({
        "ok": true,
        "phase": "render",
        "ir": ir.display().to_string(),
        "output": dest.display().to_string(),
        "total_frames": done.frames,
        "window": done.window,
        "view": done.view,
        "bytes": done.bytes,
        "decoders_opened": done.decoders_opened,
        "audio": done.audio,
        "notes": plan.notes,
    });

    if a.skip_gate {
        let mut text = format!(
            "rendered {} — {} frames, {} byte(s)",
            dest.display(),
            done.frames,
            done.bytes
        );
        text.push_str("\ngates skipped (`--skip-gate`); run `film-lang gate --output` for them");
        rendered["gated"] = json!(false);
        out.ok(text, rendered);
        return Ok(());
    }

    let profile_name = a.profile.clone().unwrap_or_else(|| "master".into());
    let opts = gate_options(
        &profile_name,
        a.gate_config.as_deref(),
        a.only.as_deref(),
        false,
        // `run` renders `plan.delivery_range()`, which is the whole programme, so
        // the file's first frame is timeline frame 0. A window render is not a
        // `run` and must not borrow this answer — which is why `run` has no
        // `--frame-origin`: there is only one value it could ever be given.
        Some(Frame(0)),
    )?;

    let g = film_gate::run(&film, &dest, &opts)?;
    let mut payload = g.to_json();
    // The render's own numbers first, then the gate's verdict on top: the
    // merged payload answers "what was rendered, and what did the gates say
    // about it", and `phase` belongs to the verdict because the verdict is what
    // the exit code is about.
    for (key, value) in rendered.as_object().expect("an object") {
        payload[key.as_str()] = value.clone();
    }
    payload["phase"] = json!("gate");
    payload["output"] = json!(dest.display().to_string());
    payload["total_frames"] = json!(done.frames);
    payload["gated"] = json!(true);

    if g.passed() {
        out.ok(g.render(), payload);
        Ok(())
    } else {
        let e = CliError::Reported(
            "run:gate",
            format!("{} gate error(s) in {}", g.error_count, dest.display()),
        );
        out.verdict(g.render(), payload, &e);
        Err(e)
    }
}

/// How a view is encoded, as the document says.
///
/// The size comes from the **view**, not from `meta`: a preview at `1/2` is a
/// smaller file of the same film, and an encoder handed the delivery size would
/// either refuse the stream or pad it. The rate is the document's
/// `output.fps`, which is the number the `av_drift` gate also measures with.
pub(crate) fn encode_spec(film: &film_ir::Film, view: &film_exec::View) -> film_exec::EncodeSpec {
    let out = &film.output;
    let mut spec = film_exec::EncodeSpec::new(view.width, view.height, out.fps);
    spec.encoder = out.encoder.clone();
    spec.video_codec = out.video_codec.clone();
    spec.crf = out.crf;
    spec.container = out.container.clone();
    spec.audio_codec = Some(out.audio_codec.clone());
    spec.audio_bitrate = out.audio_bitrate.clone();
    spec
}

/// The picture size a view is rendered at.
///
/// **`output.width` / `output.height`, not `meta`'s**, because SPEC C2 makes the
/// IR the only contract and a document is allowed to deliver at a different size
/// from the one it composes at. The working space is the plan's, so a view is
/// never free to restate it (SPEC §3).
///
/// `Scale::FULL` is a delivery; `1/4` is a contact sheet of the same film, and
/// the two differ in nothing but this number.
pub(crate) fn cmd_view(
    film: &film_ir::Film,
    plan: &film_exec::Plan,
    scale: film_exec::Scale,
) -> film_exec::View {
    let canvas = film_exec::numeric::canvas(film.output.width, film.output.height);
    film_exec::View::scaled(canvas, scale, plan.working)
}

/// Load with a parse error that is actually useful to whoever wrote the file.
fn load_strict(path: &Path) -> Result<film_ir::Film, CliError> {
    let text = project::read_document(path)
        .map_err(|e| CliError::usage(format!("cannot read `{}`: {e}", path.display())))?;
    film_ir::Film::from_json(&text).map_err(|e| {
        CliError::usage(format!(
            "`{}` is not a valid film document:\n{e}\n\
             Run `film-lang schema` for the shape, or `film-lang skeleton` for a working \
             starting point.",
            path.display()
        ))
    })
}

#[derive(clap::Subcommand)]
pub enum AssetCmd {
    /// Probe a file and register it as an asset.
    Add(AssetAdd),
    /// List registered assets.
    List,
    /// Show one asset.
    Show { id: String },
    /// Print raw ffprobe JSON for a file without touching the project.
    Probe { file: PathBuf },
    /// Detect shot boundaries and store them on the asset.
    Shots(ShotsArgs),
    /// Print an asset's shot list as timecodes.
    ShotList { id: String },
    /// Record provenance so the cut stays defensible.
    Rights(RightsArgs),
}

#[derive(Args)]
pub struct AssetAdd {
    file: PathBuf,
    /// The id clips will reference.
    #[arg(long)]
    id: Option<String>,
    /// Read a directory of numbered stills as one clip.
    ///
    /// Takes either the directory (`render/`) or a printf pattern over it
    /// (`render/frame_%05d.png`); both name the same thing, and the width is
    /// taken from the files on disk either way. The pattern derived from the
    /// files is what gets written to the project.
    #[arg(long, default_value_t = false)]
    sequence: bool,
    /// Playback rate for `--sequence`, e.g. `24` or `30000/1001`.
    ///
    /// Required with `--sequence`. A PNG carries no timing, so there is nothing
    /// to probe; picking a plausible default would make every sequence the
    /// wrong length without saying so.
    #[arg(long)]
    fps: Option<Fps>,
    /// Detect shots while adding.
    #[arg(long, default_value_t = false)]
    shots: bool,
    #[arg(long, default_value_t = 0.30)]
    threshold: f64,
    /// Provenance, recorded immediately.
    #[arg(long)]
    source: Option<String>,
    #[arg(long)]
    license: Option<String>,
    #[arg(long)]
    attribution: Option<String>,
}

#[derive(Args)]
pub struct ShotsArgs {
    id: String,
    /// Minimum scene-change score, 0..1.
    #[arg(long, default_value_t = 0.30)]
    threshold: f64,
}

#[derive(Args)]
pub struct RightsArgs {
    id: String,
    #[arg(long)]
    source: Option<String>,
    #[arg(long)]
    license: Option<String>,
    #[arg(long)]
    attribution: Option<String>,
    #[arg(long)]
    note: Option<String>,
}

pub fn asset(a: &AssetCmd, path: &Path, root: &Path, out: &Out) -> Result<(), CliError> {
    let AssetCmd::Add(add) = a else {
        let mut f = project::load(path)?;
        match a {
            AssetCmd::List => {
                let list: Vec<_> = f
                    .assets
                    .iter()
                    .map(|x| {
                        json!({
                            "id": x.id,
                            "path": x.path,
                            "duration": x.media.duration,
                            "fps": x.media.fps.to_string(),
                            "frames": x.duration_frames().0,
                            "resolution": x.media.width.zip(x.media.height).map(|(w, h)| format!("{w}x{h}")),
                            "has_audio": x.media.has_audio.unwrap_or(false),
                            "shots": x.shots.len(),
                            "rights": x.rights,
                        })
                    })
                    .collect();
                out.ok(
                    f.assets
                        .iter()
                        .map(|x| {
                            format!(
                                "{:<10} {:>8.2}s  {}  {}",
                                x.id, x.media.duration, x.media.fps, x.path
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                    list,
                );
            }
            AssetCmd::Show { id } => {
                let x = f.asset(id).ok_or_else(|| {
                    CliError::Usage(format!(
                        "no asset `{id}`. Known: {}",
                        f.assets
                            .iter()
                            .map(|a| a.id.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ))
                })?;
                out.ok(serde_json::to_string_pretty(x)?, x);
            }
            AssetCmd::Probe { file } => {
                let raw = film_media::probe_raw(file)?;
                out.ok(String::new(), raw);
            }
            AssetCmd::Shots(s) => {
                let media = {
                    let x = f
                        .asset(&s.id)
                        .ok_or_else(|| CliError::Usage(format!("no asset `{}`", s.id)))?;
                    (x.media.fps, x.duration_frames(), x.path.clone())
                };
                let full = root.join(&media.2);
                let bounds = film_media::detect_shots(&full, media.0, s.threshold)?;
                let shots = film_media::shots_from_bounds(
                    &bounds.iter().map(|sh| sh.start).collect::<Vec<_>>(),
                    media.1,
                );
                if let Some(x) = f.assets.iter_mut().find(|x| x.id == s.id) {
                    x.shots = shots.clone();
                }
                project::save(&f, path)?;
                out.ok(
                    format!("{} shot(s) detected on `{}`", shots.len(), s.id),
                    json!({"id": s.id, "count": shots.len(), "shots": shots}),
                );
            }
            AssetCmd::ShotList { id } => {
                let x = f
                    .asset(id)
                    .ok_or_else(|| CliError::Usage(format!("no asset `{id}`")))?;
                let human = x
                    .shots
                    .iter()
                    .map(|s| {
                        format!(
                            "shot {:<4} {} -> {}",
                            s.index,
                            s.start.timecode(x.media.fps),
                            s.end.timecode(x.media.fps)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                out.ok(human, json!({"id": id, "shots": x.shots}));
            }
            AssetCmd::Rights(r) => {
                let i = f
                    .assets
                    .iter()
                    .position(|x| x.id == r.id)
                    .ok_or_else(|| CliError::Usage(format!("no asset `{}`", r.id)))?;
                let e = f.assets[i].rights.get_or_insert_with(Rights::default);
                if let Some(v) = r.source.clone() {
                    e.source = Some(v);
                }
                if let Some(v) = r.license.clone() {
                    e.license = Some(v);
                }
                if let Some(v) = r.attribution.clone() {
                    e.attribution = Some(v);
                }
                if let Some(v) = r.note.clone() {
                    e.note = Some(v);
                }
                // Recorded in memory, then persisted. A provenance edit that
                // reports success without reaching the disk is worse than one
                // that fails: the caller walks away believing the cut is
                // defensible while `check` keeps raising W002 on the same asset.
                project::save(&f, path)?;
                out.ok(
                    format!("rights recorded for `{}`", r.id),
                    &f.assets[i].rights,
                );
            }
            _ => unreachable!(),
        }
        return Ok(());
    };

    // ---- add
    // A frame sequence may be named either by its directory or by the printf
    // pattern over it, because both are what a person actually has to hand:
    // the directory when browsing a render folder, the pattern when copying it
    // off a renderer's output line. The pattern is what the IR stores, but the
    // directory is what has to be scanned, so a pattern is reduced to its
    // parent here and the width is re-derived from the files either way.
    let sequence_dir = if add.sequence {
        Some(sequence_directory(&add.file))
    } else {
        None
    };
    match &sequence_dir {
        Some(dir) if !dir.is_dir() => {
            return Err(CliError::Usage(format!(
                "no frame sequence directory at {}",
                dir.display()
            )));
        }
        None if !add.file.exists() => {
            return Err(CliError::Usage(format!(
                "no such file: {}",
                add.file.display()
            )));
        }
        _ => {}
    }
    // A numbered frame sequence is probed differently from a media file: the
    // length is a file count, not a container duration, and the rate has to be
    // declared because a PNG carries no timing of its own.
    let (media, frames, stored_path, gaps) = match &sequence_dir {
        Some(dir) => {
            let fps = add.fps.ok_or_else(|| {
                CliError::Usage(
                    "--sequence needs --fps: a frame sequence has no intrinsic rate, and \
                     guessing one makes every shot the wrong length."
                        .to_string(),
                )
            })?;
            let scan = film_media::scan_sequence(dir, None)?;
            let info = film_media::probe_sequence(dir, fps)?;
            let pattern = film_media::sequence_pattern(dir, &scan);
            (info, Some(scan.len() as u32), pattern, scan.gaps)
        }
        None => (
            film_media::probe(&add.file)?,
            None,
            add.file.clone(),
            Vec::new(),
        ),
    };
    if media.duration <= 0.0 {
        return Err(CliError::Usage(format!(
            "`{}` probed to a zero duration. Is it a media file?",
            stored_path.display()
        )));
    }
    // Reported, not refused. A hole does not make the directory unusable — a
    // second render pass may be about to fill it — but it does make a render
    // refuse, and saying so here beats letting the user find out at the end.
    let gap_note = if gaps.is_empty() {
        String::new()
    } else {
        format!(
            "\n⚠ numbering hole{}: frame{} {} missing. `film-lang run` will refuse \
             until {} restored, because ffmpeg stops at the first gap and renders short \
             without an error.",
            if gaps.len() == 1 { "" } else { "s" },
            if gaps.len() == 1 { "" } else { "s" },
            gaps.iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(", "),
            if gaps.len() == 1 { "it is" } else { "they are" },
        )
    };
    let id = add.id.clone().unwrap_or_else(|| {
        add.file
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "asset".into())
    });

    let mut shots: Vec<Shot> = Vec::new();
    if add.shots {
        let bounds = film_media::detect_shots(&stored_path, media.fps, add.threshold)?;
        shots = film_media::shots_from_bounds(
            &bounds.iter().map(|s| s.start).collect::<Vec<_>>(),
            Frame(media.fps.seconds_to_frames(media.duration)),
        );
    }

    let mut f = project::load(path)?;
    if f.asset(&id).is_some() {
        return Err(CliError::Usage(format!(
            "asset id `{id}` is already used. Choose another with --id."
        )));
    }

    let rights = add
        .source
        .clone()
        .or(add.license.clone())
        .or(add.attribution.clone());
    f.assets.push(Asset {
        id: id.clone(),
        // For a sequence this is the pattern, not the directory: the width and
        // the prefix were derived from the files, so what is stored here is a
        // pattern that is known to match something.
        path: project::relativize(root, &stored_path),
        media,
        rights: rights.map(|_| Rights {
            source: add.source.clone(),
            license: add.license.clone(),
            attribution: add.attribution.clone(),
            note: None,
        }),
        shots,
        frames,
    });
    let shot_count = f.asset(&id).map(|a| a.shots.len()).unwrap_or(0);
    project::save(&f, path)?;

    out.ok(
        format!(
            "added asset `{id}` — {duration:.2}s at {fps} ({frames} frames), \
             {shot_count} shot(s){gap_note}\n\
             next: film-lang clip add --track V1 --asset {id} --in 0 --out 5s --at 0",
            duration = f.asset(&id).map(|x| x.media.duration).unwrap_or(0.0),
            fps = f
                .asset(&id)
                .map(|x| x.media.fps)
                .unwrap_or(Fps { num: 24, den: 1 }),
            frames = f.asset(&id).map(|x| x.duration_frames().0).unwrap_or(0),
        ),
        json!({
            "ok": true,
            "id": id,
            "shots": shot_count,
            "path": f.asset(&id).map(|x| x.path.clone()).unwrap_or_default(),
            "frames_on_disk": frames,
            "gaps": gaps,
        }),
    );
    Ok(())
}

/// The directory a `--sequence` path names.
///
/// A printf pattern such as `render/frame_%05d.png` is reduced to `render/`;
/// anything else is taken as the directory itself. The pattern's width is
/// deliberately not read here — the files are the authority, and a user who
/// typed the wrong width still gets a pattern that matches.
fn sequence_directory(path: &Path) -> PathBuf {
    let is_pattern = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.contains('%'));
    if is_pattern {
        path.parent().map(Path::to_path_buf).unwrap_or_default()
    } else {
        path.to_path_buf()
    }
}

// ---------------------------------------------------------------- tracks

#[derive(clap::Subcommand)]
pub enum TrackCmd {
    /// Add a track.
    Add { kind: String, id: String },
    /// List tracks and clip counts.
    List,
    /// Mute or unmute a track.
    Mute {
        id: String,
        #[arg(long, default_value_t = true)]
        muted: bool,
    },
}

pub fn track(a: &TrackCmd, path: &Path, out: &Out) -> Result<(), CliError> {
    let mut f = project::load(path)?;
    match a {
        TrackCmd::Add { kind, id } => {
            let kind = match kind.to_ascii_lowercase().as_str() {
                "video" | "v" => TrackKind::Video,
                "audio" | "a" => TrackKind::Audio,
                "caption" | "c" | "subtitle" => TrackKind::Caption,
                other => {
                    return Err(CliError::Usage(format!(
                        "unknown track kind `{other}`. Use video, audio, or caption."
                    )));
                }
            };
            if f.track(id).is_some() {
                return Err(CliError::Usage(format!("track `{id}` already exists")));
            }
            f.tracks.push(Track {
                id: id.clone(),
                kind,
                order: f
                    .tracks
                    .iter()
                    .map(|t| t.order)
                    .max()
                    .map(|top| top + 1)
                    .unwrap_or(0),
                muted: false,
                clips: vec![],
            });
            project::save(&f, path)?;
            out.done(format!("added {kind:?} track `{id}`"));
        }
        TrackCmd::List => {
            let list: Vec<_> = f
                .tracks
                .iter()
                .map(|t| {
                    json!({
                        "id": t.id,
                        "kind": t.kind,
                        "muted": t.muted,
                        "clips": t.clips.len(),
                    })
                })
                .collect();
            out.ok(
                f.tracks
                    .iter()
                    .map(|t| {
                        format!(
                            "{:<6} {:?}  {} clip(s){}",
                            t.id,
                            t.kind,
                            t.clips.len(),
                            if t.muted { "  [muted]" } else { "" }
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
                list,
            );
        }
        TrackCmd::Mute { id, muted } => {
            let tr = f
                .track_mut(id)
                .ok_or_else(|| CliError::Usage(format!("no track `{id}`")))?;
            tr.muted = *muted;
            project::save(&f, path)?;
            out.done(format!(
                "track `{id}` is now {}",
                if *muted { "muted" } else { "live" }
            ));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- clips

#[derive(clap::Subcommand)]
pub enum ClipCmd {
    /// Add a clip to a track.
    Add(ClipAdd),
    /// List clips with timecodes.
    List {
        #[arg(long)]
        track: Option<String>,
    },
    /// Change a clip's source range.
    Range {
        clip: String,
        #[arg(long)]
        r#in: String,
        #[arg(long)]
        out: String,
    },
    /// Move a clip in time or to another track.
    Move {
        clip: String,
        #[arg(long)]
        at: Option<String>,
        #[arg(long)]
        to: Option<String>,
    },
    /// Rename a clip id.
    Rename {
        clip: String,
        #[arg(long)]
        to: String,
    },
    /// Record why this cut exists.
    Intent {
        clip: String,
        #[arg(long)]
        text: String,
    },
    /// Set playback speed.
    Speed {
        clip: String,
        #[arg(long)]
        speed: f64,
    },
    /// Blend this clip in from the previous one on the same track.
    Transition(TransitionArgs),
    /// Attach a typed effect.
    Filter {
        clip: String,
        #[arg(long)]
        op: String,
        #[arg(long)]
        value: Option<String>,
    },
    /// Remove a clip.
    Remove { clip: String },
}

#[derive(Args)]
pub struct ClipAdd {
    #[arg(long)]
    track: String,
    #[arg(long)]
    asset: String,
    /// Source in-point, in the asset's own frame rate.
    #[arg(long, default_value = "0", allow_hyphen_values = true)]
    r#in: String,
    #[arg(long, allow_hyphen_values = true)]
    out: String,
    /// Where it lands on the timeline, in the film's frame rate.
    #[arg(long, default_value = "0", allow_hyphen_values = true)]
    at: String,
    #[arg(long)]
    id: Option<String>,
    #[arg(long)]
    intent: Option<String>,
    #[arg(long)]
    evidence: Option<String>,
    #[arg(long, default_value_t = 1.0)]
    speed: f64,
}

#[derive(Args)]
pub struct TransitionArgs {
    clip: String,
    /// cut, dissolve, fade_to_black, fade_from_black
    #[arg(long, default_value = "dissolve")]
    r#type: String,
    /// Length, in the film's frame rate.
    #[arg(long, default_value = "0.5s")]
    duration: String,
}

pub fn clip(a: &ClipCmd, path: &Path, out: &Out) -> Result<(), CliError> {
    let mut f = project::load(path)?;
    let film_fps = f.meta.fps;
    // Collected up front, so the `no clip` error can name the alternatives
    // without needing a borrow of `f` that the mutation below would conflict
    // with.
    let known = all_clips(&f).join(", ");

    match a {
        ClipCmd::Add(c) => {
            let asset = f
                .asset(&c.asset)
                .ok_or_else(|| {
                    CliError::Usage(format!(
                        "no asset `{asset}`. Register it with \
                     `film-lang asset add <file> --id {asset}`.",
                        asset = c.asset
                    ))
                })?
                .clone();
            let track_id = c.track.clone();
            if f.track(&track_id).is_none() {
                return Err(CliError::Usage(format!(
                    "no track `{track_id}`. Add one with `film-lang track add video {track_id}`."
                )));
            }
            let src_in = t(&c.r#in, asset.media.fps, "the in-point")?;
            let src_out = t(&c.out, asset.media.fps, "the out-point")?;
            let at = t(&c.at, film_fps, "the timeline position")?;
            let id =
                c.id.clone()
                    .unwrap_or_else(|| project::next_id(&all_clips(&f), "c", |s| s));
            if f.find_clip(&id).is_some() {
                return Err(CliError::Usage(format!("clip id `{id}` is already used")));
            }

            let next_end = f
                .track(&track_id)
                .map(|tr| {
                    tr.clips
                        .iter()
                        .map(|cl| {
                            cl.at
                                .saturating_add(film_ir::clip_len(&f, cl).unwrap_or(Frame(0)))
                        })
                        .max()
                        .unwrap_or(Frame(0))
                })
                .unwrap_or(Frame(0));

            f.track_mut(&track_id).unwrap().clips.push(Clip {
                id: id.clone(),
                asset: c.asset.clone(),
                src_in,
                src_out,
                at,
                speed: c.speed,
                // `clip add` builds a fresh clip from scalar flags, so there
                // is no incoming curve to carry. Curves reach the IR through
                // a patch document, not through this command — SPEC C9 keeps
                // new syntax in the IR rather than growing the CLI surface.
                speed_curve: None,
                opacity: 1.0,
                blend: film_ir::BlendMode::Normal,
                grade: None,
                pivot: None,
                transition_in: None,
                filters: vec![],
                caption: None,
                intent: c.intent.clone(),
                evidence: c.evidence.clone(),
            });
            f.track_mut(&track_id)
                .unwrap()
                .clips
                .sort_by_key(|c| c.at.0);
            project::save(&f, path)?;

            let suggest = if at.0 < next_end.0 {
                format!(
                    "\nwarning: this overlaps the end of the track (frame {}). \
                     Validation will refuse to render until it is moved to {} or later.",
                    next_end, next_end
                )
            } else {
                String::new()
            };
            out.ok(
                format!("added clip `{id}` on {track_id}{suggest}"),
                json!({"ok": true, "id": id, "track": track_id}),
            );
        }

        ClipCmd::List { track } => {
            // Build the rows in an explicit loop: a closure here would have to
            // capture both `f` (for clip_len) and the tracks it walks.
            let mut rows: Vec<(String, &'static str, &Clip, Frame)> = Vec::new();
            for tr in &f.tracks {
                if let Some(want) = track {
                    if &tr.id != want {
                        continue;
                    }
                }
                for c in &tr.clips {
                    rows.push((
                        tr.id.clone(),
                        tr.kind_name(),
                        c,
                        film_ir::clip_len(&f, c).unwrap_or(Frame(0)),
                    ));
                }
            }

            let list: Vec<_> = rows
                .iter()
                .map(|(tid, _, c, len)| {
                    json!({
                        "id": c.id,
                        "track": tid,
                        "asset": c.asset,
                        "at": c.at.0,
                        "at_timecode": c.at.timecode(film_fps),
                        "length_frames": len.0,
                        "src_in": c.src_in.0,
                        "src_out": c.src_out.0,
                        "transition_in": c.transition_in,
                        "speed": c.speed,
                        "speed_curve": c.speed_curve.as_ref().map(|s| serde_json::json!({
                            "interp": s.curve.interp.name(),
                            "timebase": s.curve.timebase.name(),
                            "keys": s.curve.keys.len(),
                            "mean": s.mean(),
                        })),
                        "intent": c.intent,
                    })
                })
                .collect();

            let human = rows
                .iter()
                .map(|(tid, _, c, len)| {
                    format!(
                        "{:<8} {:<5} {:>10} len {:>5}f  {}:{}-{}  {}",
                        c.id,
                        tid,
                        c.at.timecode(film_fps),
                        len.0,
                        c.asset,
                        c.src_in.0,
                        c.src_out.0,
                        c.intent.clone().unwrap_or_default()
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            out.ok(human, list);
        }

        ClipCmd::Range { clip, r#in, out: o } => {
            let asset = {
                let id = f
                    .clip(clip)
                    .ok_or_else(|| no_clip(clip, &known))?
                    .asset
                    .clone();
                f.asset(&id)
                    .ok_or_else(|| {
                        CliError::Usage(format!("clip `{clip}` names unknown asset `{id}`"))
                    })?
                    .media
                    .fps
            };
            let si = t(r#in, asset, "the in-point")?;
            let so = t(o, asset, "the out-point")?;
            f.clip_mut(clip).unwrap().src_in = si;
            f.clip_mut(clip).unwrap().src_out = so;
            project::save(&f, path)?;
            out.done(format!("`{clip}` now spans {si}..{so} in the source"));
        }

        ClipCmd::Move { clip, at, to } => {
            let (ti, ci) = f.locate_clip(clip).ok_or_else(|| no_clip(clip, &known))?;
            if let Some(dest) = to {
                if f.track(dest).is_none() {
                    return Err(CliError::Usage(format!("no track `{dest}`")));
                }
                let c = f.tracks[ti].clips.remove(ci);
                f.track_mut(dest).unwrap().clips.push(c);
                f.track_mut(dest).unwrap().clips.sort_by_key(|c| c.at.0);
            }
            if let Some(at) = at {
                let new_at = t(at, film_fps, "the timeline position")?;
                f.clip_mut(clip).unwrap().at = new_at;
            }
            for tr in f.tracks.iter_mut() {
                tr.clips.sort_by_key(|c| c.at.0);
            }
            project::save(&f, path)?;
            out.done(format!("moved `{clip}`"));
        }

        ClipCmd::Rename { clip, to } => {
            if f.find_clip(to).is_some() {
                return Err(CliError::Usage(format!("clip id `{to}` is already used")));
            }
            f.clip_mut(clip).ok_or_else(|| no_clip(clip, &known))?.id = to.clone();
            project::save(&f, path)?;
            out.done(format!("renamed `{clip}` to `{to}`"));
        }

        ClipCmd::Intent { clip, text } => {
            f.clip_mut(clip)
                .ok_or_else(|| no_clip(clip, &known))?
                .intent = Some(text.clone());
            project::save(&f, path)?;
            out.done(format!("intent recorded on `{clip}`"));
        }

        ClipCmd::Speed { clip, speed } => {
            if *speed <= 0.0 {
                return Err(CliError::usage("speed must be greater than zero"));
            }
            let target = f.clip_mut(clip).ok_or_else(|| no_clip(clip, &known))?;
            // Setting a constant rate replaces an animated one rather than
            // sitting beside it. The validator rejects a clip carrying both,
            // so leaving a stale curve here would turn a legal command into a
            // validation failure the user cannot see the cause of.
            target.speed = *speed;
            target.speed_curve = None;
            project::save(&f, path)?;
            out.done(format!("`{clip}` now plays at {speed}x"));
        }

        ClipCmd::Transition(tr) => {
            let frames = t(&tr.duration, film_fps, "the transition duration")?;
            let kind = match tr.r#type.to_ascii_lowercase().as_str() {
                "cut" => Transition::Cut,
                "dissolve" => Transition::Dissolve { frames },
                "fade_to_black" | "fadetoblack" => Transition::FadeToBlack { frames },
                "fade_from_black" | "fadefromblack" => Transition::FadeFromBlack { frames },
                other => {
                    return Err(CliError::Usage(format!(
                        "unknown transition `{other}`. v0.1 implements: cut, dissolve, \
                         fade_to_black, fade_from_black."
                    )));
                }
            };
            f.clip_mut(&tr.clip)
                .ok_or_else(|| no_clip(&tr.clip, &known))?
                .transition_in = Some(kind.clone());
            project::save(&f, path)?;
            out.ok(
                format!("`{}` now enters with a {frames}-frame transition", tr.clip),
                json!({"ok": true, "clip": tr.clip, "transition": kind}),
            );
        }

        ClipCmd::Filter { clip, op, value } => {
            let flt = match op.to_ascii_lowercase().as_str() {
                "volume" => Filter::Volume {
                    gain_db: value
                        .as_deref()
                        .and_then(|v| v.parse().ok())
                        .ok_or_else(|| CliError::usage("volume needs --value <dB>"))?,
                },
                "saturation" => Filter::ColorAdjust {
                    brightness: None,
                    contrast: None,
                    saturation: value.as_deref().and_then(|v| v.parse().ok()),
                    gamma: None,
                },
                "contrast" => Filter::ColorAdjust {
                    brightness: None,
                    contrast: value.as_deref().and_then(|v| v.parse().ok()),
                    saturation: None,
                    gamma: None,
                },
                "brightness" => Filter::ColorAdjust {
                    brightness: value.as_deref().and_then(|v| v.parse().ok()),
                    contrast: None,
                    saturation: None,
                    gamma: None,
                },
                "audio_fade" | "audio-fade" => Filter::AudioFade {
                    in_secs: value.as_deref().and_then(|v| v.parse().ok()),
                    out_secs: None,
                },
                "audio_fade_out" | "audio-fade-out" => Filter::AudioFade {
                    in_secs: None,
                    out_secs: value.as_deref().and_then(|v| v.parse().ok()),
                },
                "scale" => {
                    let v = value
                        .as_deref()
                        .ok_or_else(|| CliError::usage("scale needs --value WxH"))?;
                    let (w, h) = v.split_once(['x', 'X']).ok_or_else(|| {
                        CliError::usage("scale needs --value WxH, e.g. 1080x1920")
                    })?;
                    Filter::Scale {
                        w: w.parse()
                            .map_err(|_| CliError::usage("scale width must be a number"))?,
                        h: h.parse()
                            .map_err(|_| CliError::usage("scale height must be a number"))?,
                    }
                }
                other => {
                    return Err(CliError::Usage(format!(
                        "unknown filter `{other}`. Available: volume, brightness, contrast, \
                         saturation, audio_fade, audio_fade_out, scale."
                    )));
                }
            };
            f.clip_mut(clip)
                .ok_or_else(|| no_clip(clip, &known))?
                .filters
                .push(flt.clone());
            project::save(&f, path)?;
            out.ok(
                format!("added {flt:?} to `{clip}`"),
                json!({"ok": true, "clip": clip, "filter": flt}),
            );
        }

        ClipCmd::Remove { clip } => {
            let (ti, ci) = f.locate_clip(clip).ok_or_else(|| no_clip(clip, &known))?;
            f.tracks[ti].clips.remove(ci);
            project::save(&f, path)?;
            out.done(format!("removed `{clip}`"));
        }
    }
    Ok(())
}

fn all_clips(f: &film_ir::Film) -> Vec<String> {
    f.tracks
        .iter()
        .flat_map(|t| t.clips.iter().map(|c| c.id.clone()))
        .collect()
}

/// The "no such clip" error, rendered from a pre-collected id list.
///
/// The list is passed in rather than looked up, because these are called from
/// `ok_or_else` closures that already hold a mutable borrow of the film.
fn no_clip(id: &str, known: &str) -> CliError {
    if known.is_empty() {
        CliError::Usage(format!("no clip `{id}`. This film has no clips yet."))
    } else {
        CliError::Usage(format!("no clip `{id}`. Known: {known}"))
    }
}

// ---------------------------------------------------------------- captions

// `CaptionAdd` is boxed because `List` is a unit variant: unboxed, every
// `caption` invocation — including the ones that only list — carried the add's
// whole argument block. The box changes the enum's size, not the command line.
#[derive(clap::Subcommand)]
pub enum CaptionCmd {
    /// Add a subtitle clip. Creates a caption track if none exists.
    Add(Box<CaptionAdd>),
    /// List subtitle clips.
    List,
}

#[derive(Args)]
pub struct CaptionAdd {
    #[arg(long, default_value = "C1")]
    track: String,
    #[arg(long)]
    text: String,
    /// Duration from the in-point. Ignored when --out is given.
    #[arg(long, default_value = "2s")]
    r#in: String,
    #[arg(long, allow_hyphen_values = true)]
    out: Option<String>,
    #[arg(long, default_value = "0", allow_hyphen_values = true)]
    at: String,
    #[arg(long)]
    id: Option<String>,
    #[arg(long)]
    font: Option<String>,
    #[arg(long)]
    font_size: Option<u32>,
    #[arg(long)]
    color: Option<String>,
    /// top, middle, bottom
    #[arg(long, default_value = "bottom")]
    position: String,
}

pub fn caption(a: &CaptionCmd, path: &Path, out: &Out) -> Result<(), CliError> {
    let mut f = project::load(path)?;
    let film_fps = f.meta.fps;

    match a {
        CaptionCmd::List => {
            let list: Vec<_> = f
                .tracks
                .iter()
                .filter(|t| t.kind == TrackKind::Caption)
                .flat_map(|t| t.clips.iter())
                .map(|c| {
                    json!({
                        "id": c.id,
                        "at": c.at.0,
                        "at_timecode": c.at.timecode(film_fps),
                        "end": c.at.saturating_add(c.source_frames()).0,
                        "text": c.caption.as_ref().map(|b| b.text.clone()),
                    })
                })
                .collect();
            out.ok(
                list.iter()
                    .map(|v| {
                        format!(
                            "{:<8} {} {}",
                            v["id"].as_str().unwrap_or(""),
                            v["at_timecode"].as_str().unwrap_or(""),
                            v["text"].as_str().unwrap_or("")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
                list,
            );
        }

        CaptionCmd::Add(c) => {
            if f.track(&c.track).is_none() {
                f.tracks.push(Track {
                    id: c.track.clone(),
                    kind: TrackKind::Caption,
                    order: f
                        .tracks
                        .iter()
                        .map(|t| t.order)
                        .max()
                        .map(|top| top + 1)
                        .unwrap_or(0),
                    muted: false,
                    clips: vec![],
                });
            } else if f.track(&c.track).map(|t| t.kind) != Some(TrackKind::Caption) {
                return Err(CliError::Usage(format!(
                    "track `{}` exists but is not a caption track",
                    c.track
                )));
            }

            let at = t(&c.at, film_fps, "the caption position")?;
            let start = t(&c.r#in, film_fps, "the caption in-point")?;
            let dur = match &c.out {
                Some(o) => {
                    let end = t(o, film_fps, "the caption out-point")?;
                    Frame(end.0 - start.0)
                }
                None => start,
            };
            if dur.0 <= 0 {
                return Err(CliError::Usage(format!(
                    "caption duration is {dur} frames. Give --out a time after --in."
                )));
            }

            let position = match c.position.to_ascii_lowercase().as_str() {
                "top" => CaptionPosition::Top,
                "middle" | "center" | "centre" => CaptionPosition::Middle,
                "bottom" => CaptionPosition::Bottom,
                other => {
                    return Err(CliError::Usage(format!(
                        "unknown position `{other}`. Use top, middle, or bottom."
                    )));
                }
            };

            let style = CaptionStyle {
                font: c.font.clone(),
                font_size: c.font_size,
                color: c.color.clone(),
                outline: None,
                outline_width: None,
                back_color: None,
                position,
            };

            let id =
                c.id.clone()
                    .unwrap_or_else(|| project::next_id(&all_clips(&f), "t", |s| s));
            let tr = f.track_mut(&c.track).unwrap();
            tr.clips.push(Clip {
                id: id.clone(),
                asset: String::new(),
                src_in: Frame(0),
                src_out: dur,
                at,
                speed: 1.0,
                speed_curve: None,
                opacity: 1.0,
                blend: film_ir::BlendMode::Normal,
                grade: None,
                pivot: None,
                transition_in: None,
                filters: vec![],
                caption: Some(CaptionBody {
                    text: c.text.clone(),
                    style: Some(style),
                }),
                intent: None,
                evidence: None,
            });
            tr.clips.sort_by_key(|c| c.at.0);
            project::save(&f, path)?;

            out.ok(
                format!(
                    "caption `{id}` on {} at {} for {dur} frames",
                    c.track,
                    at.timecode(film_fps)
                ),
                json!({"ok": true, "id": id, "at": at.0, "frames": dur.0}),
            );
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- audio

#[derive(clap::Subcommand)]
pub enum AudioCmd {
    /// Set the delivery loudness target.
    Set {
        #[arg(long, allow_hyphen_values = true)]
        lufs: Option<f64>,
        #[arg(long, allow_hyphen_values = true)]
        true_peak: Option<f64>,
        #[arg(long, allow_hyphen_values = true)]
        range: Option<f64>,
    },
    /// Show the current target.
    Show,
}

pub fn audio(a: &AudioCmd, path: &Path, out: &Out) -> Result<(), CliError> {
    let mut f = project::load(path)?;
    match a {
        AudioCmd::Show => out.ok(
            format!(
                "target {:.1} LUFS, true peak {:.1} dBTP, range {:.1} LU",
                f.audio.integrated_lufs, f.audio.true_peak_db, f.audio.loudness_range
            ),
            &f.audio,
        ),
        AudioCmd::Set {
            lufs,
            true_peak,
            range,
        } => {
            if let Some(v) = lufs {
                f.audio.integrated_lufs = *v;
            }
            if let Some(v) = true_peak {
                f.audio.true_peak_db = *v;
            }
            if let Some(v) = range {
                f.audio.loudness_range = *v;
            }
            project::save(&f, path)?;
            out.ok(
                format!(
                    "loudness target is now {:.1} LUFS / {:.1} dBTP",
                    f.audio.integrated_lufs, f.audio.true_peak_db
                ),
                &f.audio,
            );
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- look

#[derive(clap::Subcommand)]
pub enum LookCmd {
    /// A labelled contact sheet of a *source file*, by asset id.
    Sheet(SheetArgs),
    /// A single source frame at a timecode, by asset id.
    Frame(FrameArgs),
    /// A dense filmstrip across a source range, by asset id.
    Strip(StripArgs),

    // ---- the timeline, which is what an agent has actually cut.
    /// A contact sheet of the timeline over a range.
    ///
    /// The same frames the delivery uses, sampled and scaled — not a render of
    /// the film first. `--from` / `--to` default to the whole film.
    Storyboard(preview::StoryboardArgs),
    /// Three frames around one edit, for judging whether the cut lands.
    Cut(preview::CutArgs),
    /// A low-resolution, watchable file of a range.
    ///
    /// Reports `frame_origin`: the file starts there, not at zero. Hand it to
    /// `film-lang gate --frame-origin` to have the gates report timeline timecodes.
    Draft(preview::DraftArgs),
    /// The timeline as data — cuts, durations, caption windows, no pixels.
    Timeline(preview::TimelineArgs),

    /// Silent stretches in a source clip.
    Silence(SilenceArgs),
    /// Integrated loudness of a source clip.
    Loudness { id: String },
}

#[derive(Args)]
pub struct SheetArgs {
    id: String,
    #[arg(long)]
    out: Option<PathBuf>,
    #[arg(long, default_value_t = 24)]
    count: usize,
    #[arg(long, default_value_t = 6)]
    cols: usize,
    #[arg(long, default_value_t = 320)]
    cell_width: u32,
    /// uniform or shots. `shots` takes one frame per detected shot, so on a
    /// continuous take it yields a single cell — use `uniform` unless shot
    /// detection has already run.
    #[arg(long, default_value = "uniform")]
    mode: String,
    /// Omit the timecode labels.
    #[arg(long, default_value_t = false)]
    no_label: bool,
}

#[derive(Args)]
pub struct FrameArgs {
    id: String,
    #[arg(long, allow_hyphen_values = true)]
    at: String,
    #[arg(long)]
    out: Option<PathBuf>,
    #[arg(long)]
    width: Option<u32>,
}

#[derive(Args)]
pub struct StripArgs {
    id: String,
    #[arg(long, allow_hyphen_values = true)]
    from: String,
    #[arg(long, allow_hyphen_values = true)]
    to: String,
    #[arg(long)]
    out: Option<PathBuf>,
    #[arg(long, default_value_t = 12)]
    count: usize,
    #[arg(long, default_value_t = 6)]
    cols: usize,
    #[arg(long, default_value_t = 320)]
    cell_width: u32,
}

#[derive(Args)]
pub struct SilenceArgs {
    id: String,
    #[arg(long, default_value_t = -30.0, allow_hyphen_values = true)]
    noise_db: f64,
    #[arg(long, default_value_t = 0.5)]
    min_duration: f64,
}

pub fn look(a: &LookCmd, path: &Path, root: &Path, out: &Out) -> Result<(), CliError> {
    let f = project::load(path)?;
    let asset_of = |id: &str| -> CliError { CliError::Usage(format!("no asset `{id}`")) };
    let sheet_opts = |count: usize, cols: usize, cell_width: u32, no_label: bool| SheetOptions {
        count,
        cols,
        cell_width,
        label: !no_label,
        font: None,
    };

    match a {
        LookCmd::Sheet(s) => {
            let asset = f.asset(&s.id).ok_or_else(|| asset_of(&s.id))?;
            let src = root.join(&asset.path);
            let wd = project::workdir(root);
            let dest = s
                .out
                .clone()
                .unwrap_or_else(|| wd.join(format!("sheet-{}.png", s.id)));
            let mode = match s.mode.to_ascii_lowercase().as_str() {
                "uniform" => SheetMode::Uniform,
                "shots" | "shot" => SheetMode::Shots,
                other => {
                    return Err(CliError::Usage(format!(
                        "unknown mode `{other}`. Use uniform or shots."
                    )));
                }
            };
            let aspect = asset.media.width.unwrap_or(1920) as f64
                / asset.media.height.unwrap_or(1080).max(1) as f64;
            let info = film_media::contact_sheet(
                &src,
                &dest,
                mode,
                asset.duration_frames(),
                asset.media.fps,
                aspect,
                &asset.shots,
                &sheet_opts(s.count, s.cols, s.cell_width, s.no_label),
            )?;
            let mut payload = info.to_json();
            let mut human = format!(
                "contact sheet -> {} ({}x{} cells, {} of them)\nLook at this image, then \
                 write the cut as IR.",
                info.out.display(),
                info.cols,
                info.rows,
                info.cells
            );
            if info.cells < 3 {
                let note = format!(
                    "only {} cell(s) were sampled. On a continuous take there is one shot to \
                     draw from — re-run with `--mode uniform --count 24`.",
                    info.cells
                );
                human.push('\n');
                human.push_str(&note);
                payload["note"] = json!(note);
            }
            out.ok(human, payload);
        }

        LookCmd::Frame(fr) => {
            let asset = f.asset(&fr.id).ok_or_else(|| asset_of(&fr.id))?;
            let at = t(&fr.at, asset.media.fps, "the frame time")?;
            let dest = fr
                .out
                .clone()
                .unwrap_or_else(|| project::workdir(root).join(format!("frame-{}.png", fr.id)));
            let p = film_media::grab_frame(
                &root.join(&asset.path),
                &dest,
                at,
                asset.media.fps,
                fr.width,
            )?;
            out.ok(
                format!("frame at {} -> {}", at.timecode(asset.media.fps), p.display()),
                json!({"ok": true, "out": p.display().to_string(), "at": at.0, "timecode": at.timecode(asset.media.fps)}),
            );
        }

        LookCmd::Strip(s) => {
            let asset = f.asset(&s.id).ok_or_else(|| asset_of(&s.id))?;
            let from = t(&s.from, f.meta.fps, "the range start")?;
            let to = t(&s.to, f.meta.fps, "the range end")?;
            let dest = s
                .out
                .clone()
                .unwrap_or_else(|| project::workdir(root).join(format!("strip-{}.png", s.id)));
            let info = film_media::filmstrip(
                &root.join(&asset.path),
                &dest,
                from,
                to,
                asset.media.fps,
                s.count,
                &sheet_opts(s.count, s.cols, s.cell_width, false),
            )?;
            out.ok(
                format!("filmstrip -> {}", info.out.display()),
                info.to_json(),
            );
        }

        LookCmd::Silence(s) => {
            let asset = f.asset(&s.id).ok_or_else(|| asset_of(&s.id))?;
            let spans =
                film_media::detect_silence(&root.join(&asset.path), s.noise_db, s.min_duration)?;
            let list: Vec<_> = spans
                .iter()
                .map(|sp| {
                    json!({
                        "start": sp.start,
                        "end": sp.end,
                        "duration": sp.duration(),
                        "start_frame": Frame(asset.media.fps.seconds_to_frames(sp.start)).0,
                        "end_frame": Frame(asset.media.fps.seconds_to_frames(sp.end)).0,
                    })
                })
                .collect();
            out.ok(
                format!(
                    "{} silent stretch(es) of {}s or longer",
                    spans.len(),
                    s.min_duration
                ),
                json!({"spans": list, "noise_db": s.noise_db, "min_duration": s.min_duration}),
            );
        }

        LookCmd::Loudness { id } => {
            let asset = f.asset(id).ok_or_else(|| asset_of(id))?;
            let l = film_media::measure_loudness(&root.join(&asset.path))?;
            out.ok(
                match l {
                    Some(v) => format!("{v:.1} LUFS integrated"),
                    None => "no measurable loudness (silent or no audio)".to_string(),
                },
                json!({"id": id, "integrated_lufs": l}),
            );
        }

        // ---- the timeline forms. Compiled once, lazily: only these four need a
        // plan, and a film whose plan will not compile says so in these terms.
        LookCmd::Storyboard(a) => {
            let plan = plan_report::compile(&f)?;
            preview::storyboard(a, &f, &plan, root, out)?;
        }
        LookCmd::Cut(a) => {
            let plan = plan_report::compile(&f)?;
            preview::cut(a, &f, &plan, root, out)?;
        }
        LookCmd::Draft(a) => {
            let plan = plan_report::compile(&f)?;
            preview::draft(a, &f, &plan, root, out)?;
        }
        LookCmd::Timeline(a) => {
            let plan = plan_report::compile(&f)?;
            preview::timeline(a, &f, &plan, out)?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- output

pub fn gate(a: &GateArgs, path: &Path, out: &Out) -> Result<(), CliError> {
    let f = project::load(path)?;
    let dest = a.output.clone().unwrap_or_else(|| default_out("final.mp4"));
    let opts = gate_options(
        &a.profile,
        a.gate_config.as_deref(),
        a.only.as_deref(),
        a.strict,
        a.frame_origin.map(Frame),
    )?;
    // `--frame-origin` is the only way to say which window this file is, because
    // `gate` is handed a path and a path cannot tell a window from a whole film.
    // Absent, it stays at `Frame(0)`, which is right for the delivery render
    // `gate` is handed far more often than anything else — and wrong, silently
    // and by exactly the origin, for a window. So the caller that rendered one
    // says so, and every finding in the report is then in programme time.

    let report = film_gate::run(&f, &dest, &opts)?;
    if report.passed() {
        out.ok(report.render(), report.to_json());
        Ok(())
    } else {
        // A failed gate is a *result*, not a malfunction: the report is the
        // deliverable, and the exit code is what tells a pipeline to stop.
        let e = CliError::Reported(
            "gate",
            format!("{} gate error(s) in {}", report.error_count, dest.display()),
        );
        let _ = out.fail(&e, report.to_json());
        Err(e)
    }
}

pub fn doctor(out: &Out) -> Result<(), CliError> {
    let mut checks = Vec::new();
    let mut hard_fail = false;
    for tool in ["ffmpeg", "ffprobe"] {
        match film_media::tool_path(tool) {
            Ok(p) => checks.push(json!({"check": tool, "ok": true, "path": p})),
            Err(e) => {
                hard_fail = true;
                checks.push(json!({"check": tool, "ok": false, "error": e.to_string()}));
            }
        }
    }

    // Which encoders actually open on this machine. Listing them is not
    // enough: a hardware encoder with too old a driver still appears, and
    // that is the failure people hit. So every H.264 encoder — hardware and
    // software — is opened for real, and the result is reported as the set
    // you can actually use.
    match film_media::available_encoders() {
        Ok(list) => {
            let mut verdict: std::collections::BTreeMap<String, bool> = Default::default();
            let probe = |name: &String, verdict: &mut std::collections::BTreeMap<String, bool>| {
                *verdict
                    .entry(name.clone())
                    .or_insert_with(|| film_media::encoder_works(name).unwrap_or(false))
            };

            for want in ["h264_nvenc", "h264_qsv", "h264_amf", "libx264"] {
                if !list.iter().any(|a| a == want) {
                    continue;
                }
                let ok = probe(&want.to_string(), &mut verdict);
                if ok {
                    checks.push(json!({"check": want, "ok": true, "path": "usable"}));
                } else {
                    checks.push(json!({
                        "check": want,
                        "ok": false,
                        "hint": "listed by ffmpeg but cannot open — usually an old driver"
                    }));
                }
            }

            let peers = film_media::same_codec_peers("h264_nvenc", &list);
            for p in peers.iter().take(10) {
                probe(p, &mut verdict);
            }
            let working: Vec<&String> = peers
                .iter()
                .filter(|p| verdict.get(*p) == Some(&true))
                .collect();
            let broken: Vec<&String> = peers
                .iter()
                .filter(|p| verdict.get(*p) == Some(&false))
                .collect();
            checks.push(json!({
                "check": "h264_encoders",
                "ok": !working.is_empty(),
                "usable": working,
                "listed_but_unusable": broken,
            }));
        }
        Err(e) => {
            hard_fail = true;
            checks.push(json!({"check": "encoders", "ok": false, "error": e.to_string()}));
        }
    }

    let opts = SheetOptions::default();
    checks.push(json!({
        "check": "label_font",
        "ok": opts.font.is_some(),
        "font": opts.font.as_ref().map(|p| p.display().to_string()),
        "hint": "set FILM_LANG_FONT to a .ttf/.otf path if contact sheets cannot be labelled",
    }));
    checks.push(json!({
        "check": "profiles",
        "ok": true,
        "value": film_gate::PROFILES.iter().map(|p| p.name).collect::<Vec<_>>(),
    }));

    let all_ok = checks.iter().all(|c| c["ok"] == json!(true));
    out.ok(
        checks
            .iter()
            .map(|c| {
                // `usable` is the answer to "what can I actually use here",
                // which is more useful than echoing back a name that cannot
                // open. `listed_but_unusable` explains the failures above it.
                let detail = c
                    .get("usable")
                    .or_else(|| c.get("path"))
                    .or_else(|| c.get("font"))
                    .or_else(|| c.get("value"))
                    .or_else(|| c.get("hint"))
                    .map(|v| match v {
                        serde_json::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    })
                    .unwrap_or_default();
                let mut line = format!(
                    "{} {:<16} {}",
                    if c["ok"] == json!(true) {
                        "ok  "
                    } else {
                        "FAIL"
                    },
                    c["check"].as_str().unwrap_or(""),
                    detail
                );
                if let Some(unusable) = c.get("listed_but_unusable") {
                    if unusable.as_array().is_some_and(|a| !a.is_empty()) {
                        line.push_str(&format!("\n{:<21} unusable: {}", "", unusable));
                    }
                }
                line
            })
            .collect::<Vec<_>>()
            .join("\n"),
        json!({"ok": all_ok, "checks": checks}),
    );
    // A non-usable *optional* encoder is reported but does not fail the check;
    // a missing tool does.
    if hard_fail {
        return Err(CliError::external(
            "required tools are missing; see `film-lang doctor --json`",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use film_ir::{Film, MediaInfo, MediaKind};

    /// A scratch project directory, removed when the test ends.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!("film-cli-{tag}"));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).expect("temp dir");
            Self(p)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const FPS: Fps = Fps { num: 24, den: 1 };

    /// One asset with no rights, which is the state W002 fires on.
    fn unprovenanced_asset() -> Asset {
        Asset {
            id: "a1".into(),
            path: "media/a1.mp4".into(),
            media: MediaInfo {
                duration: 10.0,
                kind: MediaKind::Video,
                width: Some(1920),
                height: Some(1080),
                fps: FPS,
                video_codec: Some("h264".into()),
                pix_fmt: None,
                has_audio: Some(true),
                audio_codec: Some("aac".into()),
                audio_channels: Some(2),
                sample_rate: Some(48_000),
                size_bytes: None,
                colour: None,
            },
            rights: None,
            shots: vec![],
            frames: None,
        }
    }

    /// `asset rights` has to reach the disk, not just the in-memory document.
    ///
    /// The failure it guards against is silent rather than loud: the command
    /// exits 0 and prints back the provenance it was handed, so a script
    /// carrying on downstream believes the cut is defensible, while the file is
    /// never rewritten and the next `check` still raises W002 on that asset.
    /// Asserting on the `Film` the command mutated would pass even with the
    /// bug, so the document is read back from disk and the rights are taken
    /// from that copy.
    #[test]
    fn asset_rights_persists_to_disk() {
        let dir = TempDir::new("rights-persist");
        let path = dir.path().join("cut.film");

        let mut seed = Film::new("rights", FPS, 1920, 1080);
        seed.assets.push(unprovenanced_asset());
        project::save(&seed, &path).expect("seed the document");

        asset(
            &AssetCmd::Rights(RightsArgs {
                id: "a1".into(),
                source: Some("https://example.com/cliff".into()),
                license: Some("CC-BY-4.0".into()),
                attribution: Some("A. Director".into()),
                note: Some("frames 0-240".into()),
            }),
            &path,
            dir.path(),
            &Out::new(false),
        )
        .expect("asset rights should succeed");

        // Re-read from disk. This step is the test.
        let on_disk = project::load(&path).expect("reload the document");
        let rights = on_disk
            .asset("a1")
            .and_then(|x| x.rights.as_ref())
            .expect("rights must be present in the file on disk");
        assert_eq!(rights.source.as_deref(), Some("https://example.com/cliff"));
        assert_eq!(rights.license.as_deref(), Some("CC-BY-4.0"));
        assert_eq!(rights.attribution.as_deref(), Some("A. Director"));
        assert_eq!(rights.note.as_deref(), Some("frames 0-240"));

        // And the ledger warning the command exists to silence is really gone,
        // rather than merely reported as recorded.
        let report = film_ir::validate(&on_disk);
        assert!(
            !report.issues.iter().any(|i| i.code == "W002"),
            "W002 should not survive a recorded provenance: {:?}",
            report.issues,
        );
    }

    /// A rights edit that names an asset that is not there must fail rather
    /// than quietly write a document nobody asked for.
    #[test]
    fn asset_rights_rejects_unknown_asset() {
        let dir = TempDir::new("rights-missing");
        let path = dir.path().join("cut.film");

        let mut seed = Film::new("rights", FPS, 1920, 1080);
        seed.assets.push(unprovenanced_asset());
        project::save(&seed, &path).expect("seed the document");
        let before = std::fs::read_to_string(&path).expect("read");

        let err = asset(
            &AssetCmd::Rights(RightsArgs {
                id: "nope".into(),
                source: Some("https://example.com/cliff".into()),
                license: None,
                attribution: None,
                note: None,
            }),
            &path,
            dir.path(),
            &Out::new(false),
        )
        .expect_err("an unknown asset id must not succeed");

        assert_eq!(err.kind(), "usage");
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            before,
            "a failed edit must leave the document untouched",
        );
    }
}
