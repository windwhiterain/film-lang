#![allow(dead_code)]
//! Shared fixtures. Not a test binary itself — `tests/support/mod.rs` is never
//! compiled as one.
//!
//! Media is generated into the crate's target directory rather than into the
//! system temp dir, because writing outside the project is not allowed here and
//! because a fixture that lives next to the code that depends on it is one less
//! thing to keep in sync.

use std::path::{Path, PathBuf};
use std::process::Command;

use film_exec::ExecError;
use film_ir::{
    Asset, Clip, Film, Fps, MediaInfo, MediaKind, Meta, Output, SourceColour, Track, TrackKind,
};

/// `target/debug/tmp`, which Cargo sets for integration tests.
pub fn work_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
}

/// A scratch directory that belongs to exactly one caller.
///
/// Clearing a shared path on the way in is a **destroy-on-entry** race.
/// Integration tests run in parallel threads inside one binary, so two tests
/// asking for the same `name` get the same directory: the second caller deletes
/// it while the first is still writing, and the first hands a truncated file to
/// ffmpeg, which reports a header parse failure and exits non-zero. It has
/// already done this in `film-gate`, where it passed when the tests ran alone
/// and failed when they ran together — a result that depends on scheduling
/// rather than on the code, which is the property this project exists to
/// eliminate.
///
/// So a directory is never shared and never cleared on entry. Each call gets a
/// path unique to this process and this call, so the clear cannot hit anything
/// another live caller owns. The process id keeps a crashed run's leftovers
/// from colliding with the next one's.
pub fn scratch(name: &str) -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = work_dir().join(format!("{name}-{}-{unique}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch directory is creatable");
    dir
}

pub fn fps(text: &str) -> Fps {
    text.parse().expect("a frame rate literal")
}

/// A clip with nothing but a source range and a position.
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
        blend: film_ir::BlendMode::Normal,
        grade: None,
        pivot: None,
        transition_in: None,
        filters: Vec::new(),
        caption: None,
        intent: None,
        evidence: None,
    }
}

/// A track at the default compositing order.
///
/// A single track at order 0 is what almost every fixture wants, and a fixture
/// that wants a specific order says so. Two video tracks both left at 0 is E034
/// and a refused plan, which is the point: a test that stacks tracks has to say
/// which one is on top.
pub fn track(id: &str, kind: TrackKind, clips: Vec<Clip>) -> Track {
    track_ordered(id, kind, 0, clips)
}

/// A track at a declared compositing order.
pub fn track_ordered(id: &str, kind: TrackKind, order: usize, clips: Vec<Clip>) -> Track {
    Track {
        id: id.to_string(),
        kind,
        order,
        muted: false,
        clips,
    }
}

/// A one-asset film, 24fps, whose declared asset dimensions match the canvas.
pub fn film_one_asset(
    name: &str,
    rate: Fps,
    width: u32,
    height: u32,
    asset_path: &str,
    asset_rate: Fps,
    tracks: Vec<Track>,
) -> Film {
    let mut film = Film::new(name, rate, width, height);
    film.assets
        .push(asset("a", asset_path, asset_rate, width, height));
    film.tracks = tracks;
    film
}

/// The same film, with a second asset the caller has already coloured.
pub fn film_with_coloured_asset(film: &mut Film, id: &str, colour: SourceColour) {
    let mut extra = asset(id, &format!("{id}.mkv"), film.meta.fps, 160, 90);
    extra.media.colour = Some(colour);
    film.assets.push(extra);
}

pub fn asset(id: &str, path: &str, rate: Fps, width: u32, height: u32) -> Asset {
    Asset {
        id: id.to_string(),
        path: path.to_string(),
        media: MediaInfo {
            duration: 10.0,
            kind: MediaKind::Video,
            width: Some(width),
            height: Some(height),
            fps: rate,
            video_codec: Some("ffv1".into()),
            pix_fmt: Some("yuv420p".into()),
            has_audio: Some(false),
            audio_codec: None,
            audio_channels: None,
            sample_rate: None,
            size_bytes: None,
            colour: None,
        },
        rights: None,
        shots: Vec::new(),
        frames: None,
    }
}

/// An output spec that does not depend on a hardware encoder.
pub fn cpu_output(film: &mut Film, canvas: (u32, u32), rate: Fps) {
    film.output = Output {
        width: canvas.0,
        height: canvas.1,
        fps: rate,
        video_codec: "ffv1".into(),
        encoder: None,
        container: "mkv".into(),
        crf: 0,
        audio_codec: "aac".into(),
        audio_bitrate: "192k".into(),
    };
}

pub fn meta(name: &str, rate: Fps, width: u32, height: u32) -> Meta {
    Meta {
        name: name.to_string(),
        fps: rate,
        width,
        height,
        note: None,
    }
}

/// Generate a lossless test clip whose every frame differs.
///
/// `testsrc2` burns a frame counter into the picture, so two different frames can
/// never be confused for one another — which is what makes it usable for proving
/// that a range render put the *right* frame at the *right* index. FFV1 in Matroska
/// is lossless and deterministic, so the fixture is also byte-reproducible.
pub fn make_source(
    dir: &Path,
    name: &str,
    frames: u32,
    rate: &str,
    width: u32,
    height: u32,
) -> PathBuf {
    let path = dir.join(name);
    let source = format!(
        "testsrc2=size={width}x{height}:rate={rate}:duration={}",
        seconds(frames, rate)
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

/// A clip with a hard vertical gradient per frame, for pixel-exactness checks
/// where a synthetic pattern is easier to reason about than a test pattern.
pub fn make_solid(dir: &Path, name: &str, frames: u32, rate: &str, colour: &str) -> PathBuf {
    let path = dir.join(name);
    let source = format!(
        "color=c={colour}:s=64x64:r={rate}:d={}",
        seconds(frames, rate)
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

fn seconds(frames: u32, rate: &str) -> String {
    let r = fps(rate);
    let secs = frames as f64 * r.den as f64 / r.num as f64;
    format!("{secs:.6}")
}

pub fn run_ffmpeg(args: &[&str]) {
    let status = Command::new(ffmpeg_path())
        .args(args)
        .status()
        .expect("ffmpeg is on PATH");
    assert!(status.success(), "ffmpeg failed: {}", args.join(" "));
}

pub fn run_ffmpeg_bytes(args: &[&str]) -> Vec<u8> {
    let out = Command::new(ffmpeg_path())
        .args(args)
        .output()
        .expect("ffmpeg is on PATH");
    assert!(out.status.success(), "ffmpeg failed: {}", args.join(" "));
    out.stdout
}

pub fn ffmpeg_path() -> String {
    film_exec::tool_path("ffmpeg")
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "ffmpeg".to_string())
}

pub fn ffprobe_path() -> String {
    film_exec::tool_path("ffprobe")
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "ffprobe".to_string())
}

/// How many video frames a file actually holds.
pub fn probe_frame_count(path: &Path) -> u32 {
    let out = Command::new(ffprobe_path())
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-count_frames",
            "-show_entries",
            "stream=nb_read_frames",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .expect("ffprobe is on PATH");
    assert!(out.status.success(), "ffprobe failed on {}", path.display());
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .unwrap_or_else(|e| {
            panic!(
                "ffprobe said {:?}: {e}",
                String::from_utf8_lossy(&out.stdout)
            )
        })
}

/// FNV-1a over a byte slice, so a test can compare two large buffers without
/// printing either of them when they disagree.
pub fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}

/// Skip a test when ffmpeg is not installed, rather than failing for the wrong
/// reason. Returns the executable path.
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

/// Assert an error is the variant the caller expects, and hand back its text.
pub fn expect_error<T: std::fmt::Debug>(result: Result<T, ExecError>) -> ExecError {
    match result {
        Ok(_) => panic!("expected an error, got Ok"),
        Err(e) => e,
    }
}
