//! What `run --plan-only` publishes: the film, resolved, before a pixel exists.
//!
//! # Why there is no command line here
//!
//! The old plan printed an ffmpeg command line because the plan **was** a
//! filtergraph — the command line was not a description of the render, it was
//! the render. `film-exec` builds no filtergraph: geometry, transitions,
//! blending, grading, captions and audio are arithmetic this crate does itself,
//! and ffmpeg is left with a codec. There is no command line to print, and
//! printing an invented one would be the worst of both worlds — a string that
//! looks auditable and decides nothing.
//!
//! So the plan publishes the thing the command line used to imply: **the
//! resolved film**. Which layers exist, in what z-order, where each one sits,
//! what geometry and grade and blend it carries, how its source maps onto
//! timeline frames, which joins overlap, what colour the compositor believes it
//! is working in, and how many frames come out. An agent asking "what will this
//! render do" gets an answer that does not require running it, and the answer is
//! the same object the render loop reads — [`film_exec::Plan`] — so the audit
//! and the render cannot describe different films.
//!
//! # What is deliberately *not* summarised away
//!
//! Geometry tracks and grade curves are emitted whole. A 2400-key animated shot
//! is a large JSON document and that is the honest cost of asking for it: a plan
//! that printed "zoom 1.0 -> 1.5" instead of the keys would be answering a
//! question nobody asked.

use film_exec::Plan;
use film_exec::plan::{Layer, SpeedSpec, Working, describe_colour};
use film_ir::{Film, Fps, Frame};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Compile a film the way this CLI always compiles one.
///
/// **The one place** the working space is chosen, so `--plan-only` cannot report
/// a working space the render did not use. It is SPEC §3's declaration rather
/// than a probe, and it is stated here because a plan that renders in linear
/// light while its own JSON says something else is the failure SPEC §3 exists to
/// prevent.
///
/// The source colour is **not** chosen here: each asset carries its own, and
/// `Plan::compile` reads it. That is the difference this CLI stopped making —
/// it used to pass one belief for the whole film and print a note admitting it.
pub fn compile(film: &Film) -> Result<Plan, film_exec::ExecError> {
    Plan::compile(film)
}

/// The whole resolved film, as one JSON object.
pub fn plan_json(film: &Film, plan: &Plan) -> Value {
    let fps = plan.film_fps;
    json!({
        "film": plan.name,
        "fps": fps.to_string(),
        "canvas": { "width": plan.canvas.0, "height": plan.canvas.1 },
        "working_space": plan.working.name(),
        "total_frames": plan.total.0,
        "total_timecode": tc(plan.total, fps),
        "duration_secs": fps.frames_to_seconds(plan.total.0),
        "colour": colour(plan.working, plan),
        "output": output(film, plan),
        "layers": plan.layers.iter().map(|l| layer(l, fps)).collect::<Vec<_>>(),
        "joins": plan.joins().iter().map(|j| json!({
            "kind": j.kind,
            "at": j.at.0,
            "at_timecode": tc(j.at, fps),
            "frames": j.frames.0,
            "ends_at": j.end().map(|e| e.0),
        })).collect::<Vec<_>>(),
        "transitions_consume_frames": plan.consumed_by_joins().0,
        "edits": edits(plan, fps),
        "audio": audio(plan, fps),
        "captions": captions(plan, fps),
        "notes": plan.notes,
    })
}

/// The same film in prose, for a reader rather than a parser.
pub fn plan_summary(plan: &Plan) -> String {
    let fps = plan.film_fps;
    let mut s = String::new();
    s.push_str(&format!(
        "{} — {} frame(s) ({}), {:.2}s at {} fps\n",
        plan.name,
        plan.total.0,
        tc(plan.total, fps),
        fps.frames_to_seconds(plan.total.0),
        fps,
    ));
    s.push_str(&format!(
        "canvas {}x{}, working space {}\n",
        plan.canvas.0,
        plan.canvas.1,
        plan.working.name(),
    ));
    for layer in &plan.layers {
        s.push_str(&format!(
            "  z{} {:<12} {:<12} [{} .. {}] {:>6} frames  src {}..{} @ {}\n",
            layer.z,
            layer.clip_id,
            layer.track_id,
            tc(layer.at, fps),
            tc(layer.end(), fps),
            layer.len.0,
            layer.src_in.0,
            layer.src_out.0,
            speed(&layer.speed),
        ));
    }
    let joins = plan.joins();
    if !joins.is_empty() {
        s.push_str(&format!(
            "  {} transition(s), consuming {} frame(s) of overlap\n",
            joins.len(),
            plan.consumed_by_joins().0
        ));
    }
    let cues: usize = plan.captions.iter().map(|c| c.cues.len()).sum();
    if cues > 0 {
        s.push_str(&format!("  {cues} caption cue(s)\n"));
    }
    if !plan.beds.is_empty() {
        s.push_str(&format!(
            "  {} audio bed(s), mixed at {} LUFS\n",
            plan.beds.len(),
            plan.audio.integrated_lufs
        ));
    }
    for note in &plan.notes {
        s.push_str(&format!("  note: {note}\n"));
    }
    s
}

/// The colour the renderer is working in, and what each source is read as.
///
/// **Per asset, not per film.** A document mixing an SD source with an HD one is
/// ordinary, so a single "assumed" block was never able to describe a real plan;
/// this reports what each layer was actually compiled with, and says `declared:
/// false` for the ones the document left blank so the fallback is visible before
/// delivery rather than in the delivered file.
fn colour(working: Working, plan: &Plan) -> Value {
    let mut sources: BTreeMap<&str, Value> = BTreeMap::new();
    for layer in &plan.layers {
        // One entry per asset, not per clip: forty clips off one SD source are
        // one colour, and printing it forty times would bury the one that
        // differs.
        sources.entry(layer.asset_id.as_str()).or_insert_with(|| {
            let declared = layer.colour_is_declared;
            json!({
                "read_as": describe_colour(&layer.colour),
                "declared": declared,
                "note": if declared {
                    "as stated in the asset's media.colour"
                } else {
                    "the document declares no colour for this asset; read as \
                     film_ir::SourceColour::DEFAULT"
                },
            })
        });
    }
    json!({
        "working_space": working.name(),
        "sources": sources,
        "output": { "matrix": "bt709", "range": "full" },
    })
}

/// The delivery spec the render will encode to, as the document states it.
fn output(film: &Film, plan: &Plan) -> Value {
    let out = &film.output;
    json!({
        "width": plan.canvas.0,
        "height": plan.canvas.1,
        "fps": out.fps.to_string(),
        "video_codec": out.video_codec,
        "encoder": out.encoder,
        "container": out.container,
        "crf": out.crf,
        "audio_codec": out.audio_codec,
        "audio_bitrate": out.audio_bitrate,
    })
}

fn layer(layer: &Layer, fps: Fps) -> Value {
    json!({
        "z": layer.z,
        "clip": layer.clip_id,
        "track": layer.track_id,
        "asset": layer.asset_id,
        "path": layer.asset_path,
        "source_size": { "width": layer.source_size.0, "height": layer.source_size.1 },
        "at": layer.at.0,
        "at_timecode": tc(layer.at, fps),
        "frames": layer.len.0,
        "end": layer.end().0,
        "end_timecode": tc(layer.end(), fps),
        "src_in": layer.src_in.0,
        "src_out": layer.src_out.0,
        "speed": speed(&layer.speed),
        "dest": { "x": layer.dest.x, "y": layer.dest.y, "w": layer.dest.w, "h": layer.dest.h },
        "blend": layer.blend,
        "opacity": layer.opacity,
        "source_colour": layer.colour,
        "join_in": layer.join_in,
        "join_out": layer.join_out,
        "geometry": layer.geometry,
        "grade": layer.grade,
    })
}

/// Every edit point, in timeline order, with the kind of edit it is.
///
/// Derived from the plan rather than from the IR, so it is the list of edits the
/// **compositor** will perform. One edit per clip that is not the first on its
/// track: a clip landing at a frame another track already occupies is two edits
/// at one frame, and listing both is the difference between an edit list and a
/// cut count.
pub fn edits(plan: &Plan, fps: Fps) -> Vec<Value> {
    let mut by_track: BTreeMap<&str, Vec<&Layer>> = BTreeMap::new();
    for layer in &plan.layers {
        by_track
            .entry(layer.track_id.as_str())
            .or_default()
            .push(layer);
    }
    let mut cuts: Vec<Value> = Vec::new();
    for (_, mut layers) in by_track {
        layers.sort_by_key(|l| l.at.0);
        for layer in layers.into_iter().skip(1) {
            let join = match layer.join_in {
                Some(join) => json!({ "kind": join.kind, "frames": join.frames.0 }),
                None => json!({ "kind": "cut" }),
            };
            cuts.push(json!({
                "at": layer.at.0,
                "timecode": tc(layer.at, fps),
                "clip": layer.clip_id,
                "track": layer.track_id,
                "join": join,
            }));
        }
    }
    cuts.sort_by_key(|c| c["at"].as_i64().unwrap_or_default());
    cuts
}

fn audio(plan: &Plan, fps: Fps) -> Value {
    json!({
        "integrated_lufs": plan.audio.integrated_lufs,
        "true_peak_db": plan.audio.true_peak_db,
        "beds": plan.beds.iter().map(|b| json!({
            "clip": b.clip_id,
            "track": b.track_id,
            "asset": b.asset_id,
            "at": b.at.0,
            "at_timecode": tc(b.at, fps),
            "frames": b.len.0,
            "src_in": b.src_in.0,
            "src_out": b.src_out.0,
            "gain_db": b.gain_db,
        })).collect::<Vec<_>>(),
    })
}

fn captions(plan: &Plan, fps: Fps) -> Vec<Value> {
    plan.captions
        .iter()
        .map(|track| {
            json!({
                "track": track.track_id,
                "cues": track.cues.iter().map(|cue| json!({
                    "clip": cue.clip_id,
                    "at": cue.at.0,
                    "at_timecode": tc(cue.at, fps),
                    "frames": cue.len.0,
                    "end_timecode": tc(cue.end(), fps),
                    "text": cue.text,
                    "style": cue.style,
                })).collect::<Vec<_>>(),
            })
        })
        .collect()
}

/// A speed as a person reads it.
///
/// [`SpeedSpec::Constant`] holds a numerator over `SPEED_DEN` so the arithmetic
/// is exact, and `1048576` is not what an agent auditing a cut needs to see.
fn speed(speed: &SpeedSpec) -> Value {
    match speed {
        SpeedSpec::Constant { num } => {
            json!(*num as f64 / film_exec::ledger::SPEED_DEN as f64)
        }
        SpeedSpec::Curve(curve) => json!({
            "kind": "curve",
            "keys": curve.keys.len(),
            "curve": curve,
        }),
    }
}

/// A window of the timeline, as the fields a caller must read rather than count.
///
/// `origin` is here because it is the one number a caller cannot derive: a
/// preview of `[a, b)` does not start at timeline frame zero, and the old
/// quality gates reported every finding at a plausible-looking and entirely
/// wrong timecode for exactly this reason.
pub fn window_json(fps: Fps, range: &std::ops::Range<Frame>) -> Value {
    json!({
        "origin": range.start.0,
        "origin_timecode": tc(range.start, fps),
        "end": range.end.0,
        "end_timecode": tc(range.end, fps),
        "frames": (range.end.0 - range.start.0).max(0),
        "fps": fps.to_string(),
    })
}

fn tc(frame: Frame, fps: Fps) -> String {
    frame.timecode(fps)
}
