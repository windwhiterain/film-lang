//! Running the external tools.
//!
//! ffmpeg talks to stderr, exits non-zero on partial failure, and is perfectly
//! happy to have produced a zero-byte file. Everything here exists so those
//! three facts produce one shaped error instead of a wall of log text.

use std::path::Path;
use std::process::Command;

#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    #[error("`{0}` was not found on PATH")]
    ToolMissing(String),

    #[error("`{tool}` exited with {code}\n{stderr}")]
    ToolFailed {
        tool: String,
        code: i32,
        stderr: String,
    },

    #[error("`{tool}` produced no usable output\n{stderr}")]
    ToolProducedNothing { tool: String, stderr: String },

    #[error(
        "no font available for overlay text. Set FILM_LANG_FONT to a .ttf/.otf path, or pass --no-label"
    )]
    NoFont,

    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}

impl MediaError {
    /// The tail of a tool's output, where the actual reason usually is.
    fn tail(s: &str, lines: usize) -> String {
        let all: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
        let start = all.len().saturating_sub(lines);
        all[start..].join("\n")
    }
}

/// Locate an external tool, honouring the env override first.
pub fn tool_path(name: &str) -> Result<String, MediaError> {
    let var = format!("FILM_LANG_{}", name.to_uppercase());
    if let Ok(p) = std::env::var(&var) {
        if !p.trim().is_empty() {
            return Ok(p);
        }
    }
    // On Windows the bare name may need the extension to be found.
    let candidates: Vec<String> = if cfg!(windows) {
        vec![format!("{name}.exe"), name.to_string()]
    } else {
        vec![name.to_string()]
    };
    for c in candidates {
        if which(&c) {
            return Ok(c);
        }
    }
    Err(MediaError::ToolMissing(name.to_string()))
}

fn which(cmd: &str) -> bool {
    let probe = if cfg!(windows) {
        let path = std::env::var_os("PATH").unwrap_or_default();
        std::env::split_paths(&path).any(|dir| dir.join(cmd).is_file())
    } else {
        Command::new("sh")
            .args(["-c", &format!("command -v {cmd}")])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    };
    probe
}

pub struct Output {
    pub stdout: String,
    pub stderr: String,
}

/// Run a tool and capture both streams.
///
/// `stderr` is returned even on success because ffmpeg puts its measurements
/// (`blackdetect`, `ebur128`, `showinfo`) there, and the quality gates parse
/// exactly those lines.
pub fn run(tool: &str, args: &[String]) -> Result<Output, MediaError> {
    let exe = tool_path(tool)?;
    let out = Command::new(&exe)
        .args(args)
        .output()
        .map_err(|e| MediaError::ToolFailed {
            tool: exe.clone(),
            code: -1,
            stderr: e.to_string(),
        })?;

    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();

    if !out.status.success() {
        return Err(MediaError::ToolFailed {
            tool: exe,
            code: out.status.code().unwrap_or(-1),
            stderr: MediaError::tail(&stderr, 25),
        });
    }
    Ok(Output { stdout, stderr })
}

/// Run a tool whose stderr is the point (detectors, loudness analysis).
pub fn run_for_stderr(tool: &str, args: &[String]) -> Result<String, MediaError> {
    run(tool, args).map(|o| o.stderr)
}

/// Run a tool and keep stdout as **raw bytes**.
///
/// Needed when the tool is streaming PCM to stdout: going through a `String`
/// would run it through UTF-8 decoding and quietly corrupt every sample that
/// is not valid UTF-8, which is most of them.
pub fn run_bytes(tool: &str, args: &[String]) -> Result<Vec<u8>, MediaError> {
    let exe = tool_path(tool)?;
    let out = Command::new(&exe)
        .args(args)
        .output()
        .map_err(|e| MediaError::ToolFailed {
            tool: exe.clone(),
            code: -1,
            stderr: e.to_string(),
        })?;
    if !out.status.success() {
        return Err(MediaError::ToolFailed {
            tool: exe,
            code: out.status.code().unwrap_or(-1),
            stderr: MediaError::tail(&String::from_utf8_lossy(&out.stderr), 25),
        });
    }
    Ok(out.stdout)
}

/// Build a `-ss X -i path` prefix, placed before `-i` for fast seeking.
pub fn input_args(path: &Path) -> Vec<String> {
    vec![
        "-hide_banner".into(),
        "-i".into(),
        path.display().to_string(),
    ]
}
