#![allow(dead_code)]
//! Shared fixtures for the `film-lang` integration tests. Not a test binary
//! itself — `tests/support/mod.rs` is never compiled as one.
//!
//! Every test here drives the **built binary**, because `film-cli` is a binary
//! crate with no library target: the surface an agent actually calls is
//! `film-lang`, and a unit test that reached past the argument parser would not
//! be testing whether a document the user wrote can be read at all.
//!
//! Media and scratch files are generated under the crate's own target
//! directory rather than the system temp dir, because writing outside the
//! project is not allowed here and because a fixture next to the code that
//! depends on it is one less thing to keep in sync.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use film_ir::{Asset, BlendMode, Clip, Film, Fps, MediaInfo, MediaKind, Track, TrackKind};

/// `target/debug/tmp`, which Cargo sets for integration tests.
pub fn work_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
}

/// A per-test scratch directory, cleared of any previous run's files.
///
/// Keyed by the test name, so two tests cannot collide on a fixture file name
/// the way they would sharing one directory.
pub fn scratch(test_name: &str) -> PathBuf {
    let dir = work_dir().join(test_name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch directory is creatable");
    dir
}

// ---------------------------------------------------------------- the binary

pub fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_film-lang")
}

/// Run `film-lang` with `--json`, and return the raw result.
///
/// `--json` is on every call because an agent reads this surface and the prose
/// channel is not what these tests are about.
pub fn run(args: &[&str]) -> Output {
    let mut argv: Vec<&str> = vec!["--json"];
    argv.extend_from_slice(args);
    Command::new(bin())
        .args(&argv)
        .output()
        .expect("the film-lang binary runs")
}

/// Stdout as text, for the error messages these tests assert on.
pub fn stdout_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Stdout plus stderr, because a usage error is written to stderr and which
/// stream carries it is not what any of these tests are about.
pub fn text_of(out: &Output) -> String {
    format!(
        "{}{}\n--- exit {} ---",
        stdout_of(out),
        String::from_utf8_lossy(&out.stderr),
        out.status.code().unwrap_or(-1)
    )
}

/// Stdout parsed as the JSON payload `--json` promises.
///
/// Panics with both streams, because a command that failed on the command line
/// puts the reason on stderr and leaves stdout empty — and a panic that only
/// quotes the empty half tells the reader nothing.
pub fn json_of(out: &Output) -> serde_json::Value {
    serde_json::from_str(&stdout_of(out)).unwrap_or_else(|e| {
        panic!(
            "stdout is not the JSON the flag promises: {e}\n{}",
            text_of(out)
        )
    })
}

// ---------------------------------------------------------------- documents

pub fn fps24() -> Fps {
    Fps { num: 24, den: 1 }
}

/// A film with one registered asset and no clips: valid, and small enough that
/// a test that only needs *a document* does not pay for a render.
pub fn minimal_film() -> Film {
    let mut film = Film::new("fixture", fps24(), 64, 64);
    film.tracks.push(Track {
        id: "V1".into(),
        kind: TrackKind::Video,
        order: 0,
        muted: false,
        clips: vec![],
    });
    film
}

/// Write a document exactly as given, byte for byte.
///
/// The point of this helper is that it does **not** normalise: the byte-order
/// mark tests are about what is on disk, and a helper that quietly rewrote the
/// bytes would be testing itself.
pub fn write_bytes(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("parent directory is creatable");
    }
    std::fs::write(path, bytes).expect("the document is written");
}

/// The same document with a UTF-8 BOM in front, which is what PowerShell's
/// `Set-Content -Encoding UTF8`, `.NET`'s `File.WriteAllText` and several
/// editors produce without being asked.
pub fn with_bom(document: &str) -> Vec<u8> {
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(document.as_bytes());
    bytes
}

pub fn document_of(film: &Film) -> String {
    film.to_json().expect("the film serialises")
}

// ---------------------------------------------------------------- media

pub fn asset(id: &str, path: &str) -> Asset {
    Asset {
        id: id.to_string(),
        path: path.to_string(),
        media: MediaInfo {
            duration: 1.0,
            kind: MediaKind::Video,
            width: Some(64),
            height: Some(64),
            fps: fps24(),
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
        shots: vec![],
        frames: None,
    }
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
        filters: vec![],
        caption: None,
        intent: Some(format!("fixture clip {id}")),
        evidence: None,
    }
}

pub fn track(clips: Vec<Clip>) -> Track {
    Track {
        id: "V1".into(),
        kind: TrackKind::Video,
        order: 0,
        muted: false,
        clips,
    }
}

/// A lossless solid-colour clip, so a gate under test measures the fixture and
/// not a codec.
pub fn make_solid(dir: &Path, name: &str, frames: u32, colour: &str) -> PathBuf {
    let path = dir.join(name);
    let source = format!(
        "color=c={colour}:s=64x64:r=24:d={:.6}",
        frames as f64 / 24.0
    );
    let status = Command::new(ffmpeg_path())
        .args([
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
        ])
        .status()
        .expect("ffmpeg is on PATH");
    assert!(status.success(), "ffmpeg failed to build {name}");
    path
}

pub fn ffmpeg_path() -> String {
    std::env::var("FFMPEG").unwrap_or_else(|_| "ffmpeg".to_string())
}

/// Skip a test when ffmpeg is not usable here, rather than failing it for the
/// wrong reason. Every test that renders goes through this.
pub fn require_ffmpeg() -> bool {
    match Command::new(ffmpeg_path()).arg("-version").output() {
        Ok(o) if o.status.success() => true,
        _ => {
            eprintln!("skipping: ffmpeg is not usable here");
            false
        }
    }
}
