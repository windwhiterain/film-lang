//! `film-lang look` on the **timeline**, not on a source file.
//!
//! # Why this exists
//!
//! Every other `look` command addresses a registered asset by id. There was no
//! code path that could show the timeline at all, so an agent that had just cut
//! a film and wanted to see what it had cut had to render the whole thing —
//! measured at 56 seconds for a four-minute piece. Thirteen Python scripts
//! existed to work around that.
//!
//! Here it is milliseconds, and the reason is structural rather than a matter of
//! tuning: every form below is [`film_exec::Renderer::frames`] with a different
//! range and a different scale. Preview and delivery are one entry point
//! (SPEC C13), so a preview cannot drift from the film it previews.
//!
//! | form | command | renders |
//! |---|---|---|
//! | contact sheet over a range | `look storyboard` | `count` sampled frames |
//! | triptych around a cut | `look cut` | 3 frames |
//! | low-resolution draft | `look draft` | every frame in a range |
//! | projection | `look timeline` | nothing |
//!
//! # Where every position comes from
//!
//! A range render does not start at timeline frame zero, so **nothing here
//! counts**. Every cell label, every reported frame, every timecode and the
//! window itself is read from the ledger's `origin` (see
//! [`film_exec::ledger::FrameLedger`]). The old quality gates mapped detector
//! seconds back to timeline frames by counting from zero, which on a range
//! render put every finding at a plausible-looking and entirely wrong timecode;
//! a preview that did the same would be the same defect wearing a new command.

use clap::Args;
use std::path::{Path, PathBuf};
use std::time::Instant;

use film_exec::preview::{self as exec_preview, SheetOptions};
use film_exec::{DecodeConfig, Plan, Renderer, Scale};
use film_ir::{Film, Frame};
use serde_json::{Value, json};

use crate::cmd::{cmd_view, encode_spec, t};
use crate::out::{CliError, Out};
use crate::project;

// ---------------------------------------------------------------- arguments

/// A contact sheet over a range of the timeline.
#[derive(Args)]
pub struct StoryboardArgs {
    /// Start of the range, as frames, seconds or `HH:MM:SS:FF`.
    ///
    /// Defaults to the start of the film. Both ends default to the whole film,
    /// so a bare `look storyboard` shows the cut you have.
    #[arg(long, allow_hyphen_values = true)]
    pub from: Option<String>,
    #[arg(long, allow_hyphen_values = true)]
    pub to: Option<String>,
    /// Fraction of the delivery picture, as a rational: `1/2`, `1/4`, `1/6`.
    #[arg(long, default_value = "1/4")]
    pub scale: String,
    /// How many frames to show.
    #[arg(long, default_value_t = 12)]
    pub count: usize,
    #[arg(long, default_value_t = 4)]
    pub cols: usize,
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// Draw no timecodes on the cells. The frames are still listed in the JSON.
    #[arg(long, default_value_t = false)]
    pub no_label: bool,
}

/// Three frames around one edit.
#[derive(Args)]
pub struct CutArgs {
    /// The frame the cut lands on: the first frame of the incoming clip.
    #[arg(long, allow_hyphen_values = true)]
    pub at: String,
    /// Fraction of the delivery picture, as a rational.
    #[arg(long, default_value = "1/2")]
    pub scale: String,
    #[arg(long)]
    pub out: Option<PathBuf>,
    #[arg(long, default_value_t = false)]
    pub no_label: bool,
}

/// A watchable, low-resolution file of a range.
#[derive(Args)]
pub struct DraftArgs {
    #[arg(long, allow_hyphen_values = true)]
    pub from: Option<String>,
    #[arg(long, allow_hyphen_values = true)]
    pub to: Option<String>,
    /// Fraction of the delivery picture, as a rational.
    #[arg(long, default_value = "1/2")]
    pub scale: String,
    #[arg(long)]
    pub out: Option<PathBuf>,
}

/// The timeline as data: cuts, durations, caption windows, and no pixels.
#[derive(Args)]
pub struct TimelineArgs {
    /// Only report edits and caption windows inside this range.
    #[arg(long, allow_hyphen_values = true)]
    pub from: Option<String>,
    #[arg(long, allow_hyphen_values = true)]
    pub to: Option<String>,
}

// ---------------------------------------------------------------- commands

pub fn storyboard(
    a: &StoryboardArgs,
    film: &Film,
    plan: &Plan,
    root: &Path,
    out: &Out,
) -> Result<(), CliError> {
    let started = Instant::now();
    let fps = plan.film_fps;
    let scale = scale_of(&a.scale)?;
    let range = window(film, plan, a.from.as_deref(), a.to.as_deref())?;
    let samples = exec_preview::sample(&range, a.count);
    if samples.is_empty() {
        return Err(CliError::usage(format!(
            "the range {}..{} has no frames to show: the film is {} frames",
            range.start.0, range.end.0, plan.total.0
        )));
    }
    let view = cmd_view(film, plan, scale);
    let dest = a.out.clone().unwrap_or_else(|| {
        project::workdir(root).join(format!("storyboard-{}-{}.png", range.start.0, range.end.0))
    });
    let opts = SheetOptions {
        cols: a.cols,
        label: !a.no_label,
        font: None,
        workers: exec_preview::default_workers(),
    };
    let mut renderer = Renderer::new(plan.clone(), root, view.clone(), DecodeConfig::default());
    let sheet = exec_preview::sheet(&mut renderer, &range, &samples, &dest, &opts)?;

    let payload = sheet_json(&sheet, fps, &range, view, &started);
    out.ok(
        format!(
            "storyboard -> {} ({} cells, {}x{}, {}x{} each)\n\
             cells: {}\nLook at this image, then cite a frame from `frames` when you cut.",
            sheet.out.display(),
            sheet.cells,
            sheet.cols,
            sheet.rows,
            sheet.cell_width,
            sheet.cell_height,
            times(&sheet.frames, fps)
                .iter()
                .take(4)
                .cloned()
                .collect::<Vec<_>>()
                .join("  "),
        ),
        payload,
    );
    Ok(())
}

pub fn cut(a: &CutArgs, film: &Film, plan: &Plan, root: &Path, out: &Out) -> Result<(), CliError> {
    let started = Instant::now();
    let fps = plan.film_fps;
    let scale = scale_of(&a.scale)?;
    let at = t(&a.at, fps, "`--at`")?;
    if at.0 < 0 || at.0 >= plan.total.0 {
        return Err(CliError::usage(format!(
            "`--at {}` is {} frame(s), outside the film's {} frame(s) ({}..{})",
            a.at, at.0, plan.total.0, 0, plan.total.0
        )));
    }
    // SPEC §1: the triptych is `render(a-1..b+1)` — the last frame before the
    // edit, the frame the edit lands on, and the first frame after it. A cut at
    // the very start or the very end has one side missing, and says so rather
    // than padding with a frame from somewhere else.
    let range = Frame(at.0 - 1).max(Frame(0))..Frame((at.0 + 2).min(plan.total.0));
    let samples = exec_preview::sample(&range, 3);
    let view = cmd_view(film, plan, scale);
    let dest = a
        .out
        .clone()
        .unwrap_or_else(|| project::workdir(root).join(format!("cut-{}.png", at.0)));
    let opts = SheetOptions {
        cols: 3,
        label: !a.no_label,
        font: None,
        workers: exec_preview::default_workers(),
    };
    let mut renderer = Renderer::new(plan.clone(), root, view.clone(), DecodeConfig::default());
    let sheet = exec_preview::sheet(&mut renderer, &range, &samples, &dest, &opts)?;

    let mut payload = sheet_json(&sheet, fps, &range, view, &started);
    payload["form"] = json!("cut");
    payload["cut"] = cut_json(plan, at, fps, &sheet.frames);
    // An edit at the film's first or last frame has one side of the triptych
    // missing, and the count says so rather than quietly drawing two cells.
    let missing = if range.start.0 == at.0 {
        Some("nothing precedes this frame: it is the film's first")
    } else if range.end.0 == at.0 + 2 {
        Some("nothing follows this frame: it is the film's last")
    } else {
        None
    };
    if let Some(missing) = missing {
        payload["note"] = json!(missing);
    }
    out.ok(
        format!(
            "triptych -> {}\n{}\ncells: {}",
            sheet.out.display(),
            cut_prose(plan, at, fps),
            times(&sheet.frames, fps).join("  "),
        ),
        payload,
    );
    Ok(())
}

pub fn draft(
    a: &DraftArgs,
    film: &Film,
    plan: &Plan,
    root: &Path,
    out: &Out,
) -> Result<(), CliError> {
    let started = Instant::now();
    let fps = plan.film_fps;
    let scale = scale_of(&a.scale)?;
    let range = window(film, plan, a.from.as_deref(), a.to.as_deref())?;
    if range.end.0 <= range.start.0 {
        return Err(CliError::usage(format!(
            "the range {}..{} has no frames in it: the film is {} frames",
            range.start.0, range.end.0, plan.total.0
        )));
    }
    let view = cmd_view(film, plan, scale);
    let dest = a.out.clone().unwrap_or_else(|| {
        project::workdir(root).join(format!(
            "draft-{}-{}.{}",
            range.start.0, range.end.0, film.output.container
        ))
    });
    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let spec = encode_spec(film, &view);
    let done = film_exec::render::render_to_file(
        plan,
        root,
        view.clone(),
        range.clone(),
        &dest,
        &spec,
        DecodeConfig::default(),
    )?;

    let mut payload = json!({
        "ok": true,
        "form": "draft",
        "output": dest.display().to_string(),
        "window": done.window,
        "view": done.view,
        "frames": done.frames,
        "bytes": done.bytes,
        "audio": done.audio,
        // The one number a consumer cannot derive, stated where it is read.
        "frame_origin": done.window.origin,
        "gateable": false,
        // Stated as a fact and handed to a flag, not as arithmetic for the
        // reader to do. The old note told the agent to add `frame_origin` to
        // every finding, which was wrong whenever the reader forgot and worse
        // than wrong once `--frame-origin` existed: it would have said to add
        // an origin the gate had already accounted for.
        "note": "this file starts at `frame_origin`, not at zero. If you gate it, pass \
                 that number as `film-lang gate --frame-origin <frame_origin>`: the gates then \
                 report timeline timecodes, and every finding already carries the origin, so do \
                 not add it to them again.",
        "elapsed_ms": started.elapsed().as_millis() as u64,
    });
    payload["range"] = crate::plan_report::window_json(fps, &range);
    out.ok(
        format!(
            "draft -> {} ({} frames at {}x{}, {} byte(s))\n\
             this file begins at timeline frame {} ({}); it is the film, not the film from zero.",
            dest.display(),
            done.frames,
            view.width,
            view.height,
            done.bytes,
            done.window.origin,
            Frame(done.window.origin).timecode(fps),
        ),
        payload,
    );
    Ok(())
}

pub fn timeline(a: &TimelineArgs, film: &Film, plan: &Plan, out: &Out) -> Result<(), CliError> {
    let fps = plan.film_fps;
    let range = window(film, plan, a.from.as_deref(), a.to.as_deref())?;
    let (lo, hi) = (range.start.0, range.end.0);
    let inside = |at: i64| at >= lo && at <= hi;

    let clips: Vec<Value> = plan
        .layers
        .iter()
        .filter(|l| inside(l.at.0))
        .map(|l| {
            json!({
                "z": l.z,
                "clip": l.clip_id,
                "track": l.track_id,
                "asset": l.asset_id,
                "at": l.at.0,
                "at_timecode": l.at.timecode(fps),
                "frames": l.len.0,
                "seconds": fps.frames_to_seconds(l.len.0),
                "end": l.end().0,
                "end_timecode": l.end().timecode(fps),
                "src_in": l.src_in.0,
                "src_out": l.src_out.0,
                "blend": l.blend,
                "opacity": l.opacity,
                "transition_in": l.join_in,
            })
        })
        .collect();
    let captions: Vec<Value> = plan
        .captions
        .iter()
        .flat_map(|track| {
            track.cues.iter().map(move |cue| {
                json!({
                    "track": track.track_id,
                    "clip": cue.clip_id,
                    "at": cue.at.0,
                    "at_timecode": cue.at.timecode(fps),
                    "frames": cue.len.0,
                    "end": cue.end().0,
                    "end_timecode": cue.end().timecode(fps),
                    "text": cue.text,
                })
            })
        })
        .filter(|c| inside(c["at"].as_i64().unwrap_or_default()))
        .collect();

    let payload = json!({
        "ok": true,
        "form": "projection",
        // Said explicitly, because the difference from a storyboard is the whole
        // point of having both: this one is instant and looks at nothing.
        "rendered": false,
        "pixels": 0,
        "fps": fps.to_string(),
        "range": crate::plan_report::window_json(fps, &range),
        "film_frames": plan.total.0,
        "film_timecode": plan.total.timecode(fps),
        "clips": clips,
        // The same edit list `--plan-only` publishes, so a projection and a plan
        // cannot disagree about where the film changes.
        "edits": crate::plan_report::edits(plan, fps)
            .into_iter()
            .filter(|e| inside(e["at"].as_i64().unwrap_or_default()))
            .collect::<Vec<_>>(),
        "captions": captions,
        "audio": {
            "integrated_lufs": plan.audio.integrated_lufs,
            "true_peak_db": plan.audio.true_peak_db,
            "beds": plan.beds.iter().map(|b| json!({
                "clip": b.clip_id,
                "track": b.track_id,
                "at": b.at.0,
                "at_timecode": b.at.timecode(fps),
                "frames": b.len.0,
                "gain_db": b.gain_db,
            })).collect::<Vec<_>>(),
        },
        "notes": plan.notes,
    });
    out.ok(
        format!(
            "{} — {} clip(s), {} edit(s), {} caption cue(s) over {} frames\n\
             no pixels were rendered. Use `look storyboard` to look at the frames.",
            film.meta.name,
            plan.layers.len(),
            crate::plan_report::edits(plan, fps).len(),
            plan.captions.iter().map(|c| c.cues.len()).sum::<usize>(),
            plan.total.0,
        ),
        payload,
    );
    Ok(())
}

// ---------------------------------------------------------------- shared

/// The window a preview covers.
///
/// Clamped to the film, and **not** clamped to zero-based ranges: the range a
/// caller asked for is carried, so every position reported downstream can be
/// turned back into a timeline frame by adding `origin`.
fn window(
    film: &Film,
    plan: &Plan,
    from: Option<&str>,
    to: Option<&str>,
) -> Result<std::ops::Range<Frame>, CliError> {
    let fps = film.meta.fps;
    let start = match from {
        Some(raw) => t(raw, fps, "`--from`")?,
        None => Frame(0),
    };
    let end = match to {
        Some(raw) => t(raw, fps, "`--to`")?,
        None => plan.total,
    };
    let start = Frame(start.0.max(0)).min(plan.total);
    let end = Frame(end.0.max(0)).min(plan.total);
    Ok(start..end.max(start))
}

/// A scale as an exact rational.
///
/// `1/4` and not `0.25`: the output size must be the same integer on every
/// machine (SPEC C3), and a binary `0.25` times 1921 is not.
fn scale_of(raw: &str) -> Result<Scale, CliError> {
    let (num, den) = match raw.split_once('/') {
        Some((n, d)) => (n.trim(), d.trim()),
        None => (raw.trim(), "1"),
    };
    let num: u32 = num.parse().map_err(|_| bad_scale(raw))?;
    let den: u32 = den.parse().map_err(|_| bad_scale(raw))?;
    Scale::new(num, den).map_err(|_| bad_scale(raw))
}

fn bad_scale(raw: &str) -> CliError {
    CliError::usage(format!(
        "`--scale {raw}` is not a scale.\nUse a positive rational: `--scale 1/2`, `1/4`, `1/6`."
    ))
}

/// One sheet's report, with the labelling stated rather than assumed.
fn sheet_json(
    sheet: &exec_preview::Sheet,
    fps: film_ir::Fps,
    range: &std::ops::Range<Frame>,
    view: film_exec::View,
    started: &Instant,
) -> Value {
    json!({
        "ok": true,
        "form": "storyboard",
        "out": sheet.out.display().to_string(),
        "window": crate::plan_report::window_json(fps, range),
        "view": view.describe(),
        "cells": sheet.cells,
        "cols": sheet.cols,
        "rows": sheet.rows,
        "cell_width": sheet.cell_width,
        "cell_height": sheet.cell_height,
        "labelled": sheet.labelled,
        // The two numbers that say what a preview cost: frames pulled out of
        // the render loop, and the subprocesses those frames needed.
        "frames_pulled": sheet.frames_pulled,
        "decoders_opened": sheet.decoders_opened,
        "frames": sheet.frames.iter().map(|f| f.0).collect::<Vec<_>>(),
        "times": times(&sheet.frames, fps),
        "labels": {
            "domain": "timeline",
            "format": "HH:MM:SS:FF at the film's nominal frame rate",
            "note": "cells are labelled with the timeline frame they show, not the source \
                     frame they came from; `frames` and `times` are the same list",
        },
        "elapsed_ms": started.elapsed().as_millis() as u64,
    })
}

/// What edit, if any, lands on `at`, and which frame belongs to which side.
fn cut_json(plan: &Plan, at: Frame, fps: film_ir::Fps, cells: &[Frame]) -> Value {
    let incoming = plan.layers.iter().find(|l| l.at.0 == at.0);
    let outgoing = incoming.and_then(|l| {
        plan.layers
            .iter()
            .filter(|o| o.track_id == l.track_id && o.at.0 < l.at.0)
            .max_by_key(|o| o.at.0)
    });
    let sides: Vec<Value> = cells
        .iter()
        .map(|frame| {
            json!({
                "frame": frame.0,
                "timecode": frame.timecode(fps),
                "side": match incoming {
                    Some(l) if frame.0 == at.0 => format!("in: {}", l.clip_id),
                    Some(_) if frame.0 < at.0 => format!(
                        "out: {}",
                        outgoing.map(|o| o.clip_id.as_str()).unwrap_or("(unknown)")
                    ),
                    _ => "(no clip lands here)".to_string(),
                },
            })
        })
        .collect();
    json!({
        "at": at.0,
        "timecode": at.timecode(fps),
        "lands_on_a_cut": incoming.is_some(),
        "from_clip": outgoing.map(|o| o.clip_id.clone()),
        "to_clip": incoming.map(|l| l.clip_id.clone()),
        "transition": incoming.and_then(|l| l.join_in),
        "cells": sides,
    })
}

fn cut_prose(plan: &Plan, at: Frame, fps: film_ir::Fps) -> String {
    let incoming = plan.layers.iter().find(|l| l.at.0 == at.0);
    match incoming {
        Some(layer) => {
            let outgoing = plan
                .layers
                .iter()
                .filter(|o| o.track_id == layer.track_id && o.at.0 < layer.at.0)
                .max_by_key(|o| o.at.0);
            let join = match layer.join_in {
                Some(j) => format!("a {}-frame {}", j.frames.0, j.kind.name()),
                None => "a hard cut".to_string(),
            };
            format!(
                "{} ({}): {} -> {}, {}",
                at.timecode(fps),
                layer.track_id,
                outgoing.map(|o| o.clip_id.as_str()).unwrap_or("(start)"),
                layer.clip_id,
                join,
            )
        }
        None => format!(
            "{}: no clip starts here — {} ",
            at.timecode(fps),
            plan.layers
                .iter()
                .find(|l| l.alive_at(at))
                .map(|l| format!("{} is on screen", l.clip_id))
                .unwrap_or_else(|| "nothing is on screen".to_string()),
        ),
    }
}

fn times(frames: &[Frame], fps: film_ir::Fps) -> Vec<String> {
    frames.iter().map(|f| f.timecode(fps)).collect()
}
