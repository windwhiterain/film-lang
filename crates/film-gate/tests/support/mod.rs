#![allow(dead_code)]
//! Shared fixtures. Not a test binary itself — `tests/support/mod.rs` is never
//! compiled as one.
//!
//! Media is generated under the crate's own target directory rather than the
//! system temp dir, because writing outside the project is not allowed here and
//! because a fixture next to the code that depends on it is one less thing to
//! keep in sync.
//!
//! These are small copies of the helpers in `crates/film-exec/tests/support`.
//! They are copies rather than a shared crate because `tests/support/mod.rs` is
//! private to the test binary that declares it, and a test in one crate cannot
//! reach into another crate's tests.

use std::path::{Path, PathBuf};
use std::process::Command;

use film_gate::{Finding, GateOptions};
use film_ir::{Asset, BlendMode, Clip, Film, Fps, MediaInfo, MediaKind, Track, TrackKind};

/// `target/debug/tmp`, which Cargo sets for integration tests.
pub fn work_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
}

/// A scratch directory that belongs to exactly one caller.
///
/// The obvious implementation — `work_dir().join(name)`, cleared on the way in
/// — is a **destroy-on-entry** race, and it is not a rare one. Integration tests
/// run in parallel threads inside one binary, so four tests asking for
/// `"loudness_master"` get the same path: the second caller deletes the
/// directory while the first is still writing its `tone.mkv`, and the first then
/// hands a truncated file to ffmpeg, which reports `EBML header parsing failed`
/// and exits non-zero. It passes when the tests run one at a time and fails when
/// they run together, which is the worst possible property for a suite: the
/// result depends on scheduling rather than on the code.
///
/// So a directory is never shared and never cleared on entry. Each call gets a
/// path unique to this process and this call, which makes the clear a no-op in
/// practice and safe in principle: no other live caller can own it. The process
/// id is in the name so a crashed run's directories do not collide with the
/// next one's.
pub fn scratch(name: &str) -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = work_dir().join(format!("{name}-{}-{unique}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch directory is creatable");
    dir
}

pub fn fps24() -> Fps {
    Fps { num: 24, den: 1 }
}

pub fn clip(id: &str, asset: &str, src_in: i64, src_out: i64, at: i64) -> Clip {
    Clip {
        id: id.to_string(),
        asset: asset.to_string(),
        src_in: film_ir::Frame(src_in),
        src_out: film_ir::Frame(src_out),
        at: film_ir::Frame(at),
        speed: 1.0,
        speed_curve: None,
        opacity: 1.0,
        blend: BlendMode::Normal,
        grade: None,
        pivot: None,
        transition_in: None,
        filters: Vec::new(),
        caption: None,
        intent: None,
        evidence: None,
    }
}

pub fn track(id: &str, kind: TrackKind, clips: Vec<Clip>) -> Track {
    Track {
        id: id.to_string(),
        kind,
        order: 0,
        muted: false,
        clips,
    }
}

pub fn asset(id: &str, path: &str, width: u32, height: u32) -> Asset {
    Asset {
        id: id.to_string(),
        path: path.to_string(),
        media: MediaInfo {
            duration: 10.0,
            kind: MediaKind::Video,
            width: Some(width),
            height: Some(height),
            fps: fps24(),
            video_codec: Some("ffv1".into()),
            pix_fmt: Some("yuv420p".into()),
            has_audio: Some(false),
            audio_codec: None,
            audio_channels: None,
            sample_rate: None,
            size_bytes: None,
        },
        rights: None,
        shots: Vec::new(),
        frames: None,
    }
}

/// Generate a lossless solid-colour clip.
pub fn make_solid(dir: &Path, name: &str, frames: u32, colour: &str) -> PathBuf {
    let path = dir.join(name);
    let source = format!(
        "color=c={colour}:s=64x64:r=24:d={:.6}",
        frames as f64 / 24.0
    );
    run_ffmpeg(&[
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        &source,
        "-frames:v",
        &frames.to_string(),
        "-c:v",
        "ffv1",
        "-pix_fmt",
        "yuv420p",
        &path.display().to_string(),
    ]);
    path
}

/// Generate a file with a loud tone on the audio stream.
///
/// Measured rather than assumed: this fixture lands around -27 LUFS, which is
/// at least 4 LU from every target the loudness tests compare against, so the
/// assertions turn on *which* target was used and not on a number a different
/// ffmpeg build could shift across the 1 LU tolerance.
pub fn make_tone(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    run_ffmpeg(&[
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=1000:sample_rate=48000:duration=2",
        "-af",
        "volume=0.5",
        "-c:a",
        "aac",
        "-b:a",
        "128k",
        &path.display().to_string(),
    ]);
    path
}

/// A lossless CPU output, so a read-back measures the compositor and not a
/// codec.
fn lossless() -> film_exec::EncodeSpec {
    let mut spec = film_exec::EncodeSpec::new(64, 64, fps24());
    spec.video_codec = "ffv1".to_string();
    spec.container = "mkv".to_string();
    spec.crf = 0;
    spec.audio_codec = None;
    spec
}

/// Render `range` of a film to a file, through the same compositor a delivery
/// render uses.
///
/// `Plan::compile_with` + `render_to_file` is the path `film-lang run` takes,
/// so a gate tested against a file built here is tested against a real windowed
/// render and not a synthetic stand-in.
pub fn render_window(
    film: &Film,
    dir: &Path,
    name: &str,
    range: std::ops::Range<film_ir::Frame>,
) -> PathBuf {
    let plan = film_exec::Plan::compile_with(
        film,
        film_exec::plan::SourceColour::default(),
        film_exec::Working::Linear,
    )
    .expect("the film compiles");
    let out = dir.join(name);
    film_exec::render::render_to_file(
        &plan,
        dir,
        film_exec::View::for_plan(&plan),
        range,
        &out,
        &lossless(),
        film_exec::DecodeConfig::default(),
    )
    .expect("the render completes");
    out
}

/// The timeline frames a list of findings names, in order.
pub fn frames_of(findings: &[Finding]) -> Vec<i64> {
    findings.iter().filter_map(|f| f.at.map(|a| a.0)).collect()
}

pub fn run_ffmpeg(args: &[&str]) {
    let status = Command::new(ffmpeg_path())
        .args(args)
        .status()
        .expect("ffmpeg is on PATH");
    assert!(status.success(), "ffmpeg failed: {}", args.join(" "));
}

pub fn ffmpeg_path() -> String {
    film_exec::tool_path("ffmpeg")
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "ffmpeg".to_string())
}

/// Skip a test when ffmpeg is not usable here, rather than failing for the
/// wrong reason. Returns the executable path.
pub fn require_ffmpeg() -> Option<String> {
    let exe = film_exec::tool_path("ffmpeg").ok()?;
    let status = Command::new(&exe).arg("-version").output();
    match status {
        Ok(o) if o.status.success() => Some(exe.display().to_string()),
        _ => {
            eprintln!("skipping: ffmpeg is not usable here");
            None
        }
    }
}

/// Default gate options, with the origin the test chose.
pub fn opts(origin: film_ir::Frame) -> GateOptions {
    GateOptions {
        frame_origin: origin,
        ..Default::default()
    }
}
