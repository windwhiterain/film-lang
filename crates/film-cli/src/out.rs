//! Output and error plumbing.
//!
//! An agent driving this tool parses stdout. So: every command supports
//! `--json`, failures emit a JSON object rather than a sentence on stderr, and
//! the exit code is meaningful. Exit 1 means "the gates said no" — which is a
//! *result*, not a malfunction, and must be distinguishable from a crash.

use serde::Serialize;
use std::io::Write;

/// Exit codes. Stable: a skill file can branch on them.
pub mod exit {
    /// Everything asked for succeeded.
    pub const OK: i32 = 0;
    /// The work ran, but a gate or validation rejected the result.
    pub const REJECTED: i32 = 1;
    /// Bad arguments, or a request the tool cannot make sense of.
    pub const USAGE: i32 = 2;
    /// ffmpeg / ffprobe / a file on disk got in the way.
    pub const EXTERNAL: i32 = 3;
}

/// Errors the CLI can return, tagged with the exit code each one implies.
#[derive(Debug)]
pub enum CliError {
    Usage(String),
    Rejected(String),
    External(String),
    /// A gate or validation already reported this in full. The dispatcher
    /// must set the exit code but must **not** print a second, vaguer copy.
    Reported(&'static str, String),
}

impl CliError {
    /// Shorthand so call sites read as `usage("...")` rather than
    /// `CliError::Usage("...".to_string())`.
    pub fn usage(m: impl Into<String>) -> Self {
        Self::Usage(m.into())
    }
    pub fn external(m: impl Into<String>) -> Self {
        Self::External(m.into())
    }

    /// Which stage already produced the full report, e.g. `"run:gate"`.
    ///
    /// Carried in the JSON payload so an agent can tell "validation rejected
    /// the IR" apart from "the render was fine but a quality gate said no" —
    /// two failures that need opposite responses.
    pub fn stage(&self) -> Option<&'static str> {
        match self {
            Self::Reported(stage, _) => Some(stage),
            _ => None,
        }
    }
}

impl CliError {
    pub fn code(&self) -> i32 {
        match self {
            Self::Usage(_) => exit::USAGE,
            Self::Rejected(_) | Self::Reported(..) => exit::REJECTED,
            Self::External(_) => exit::EXTERNAL,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::Usage(_) => "usage",
            Self::Rejected(_) | Self::Reported(..) => "rejected",
            Self::External(_) => "external",
        }
    }

    /// True when the command already printed everything worth printing.
    pub fn already_reported(&self) -> bool {
        matches!(self, Self::Reported(..))
    }
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CliError::Usage(m) | CliError::Rejected(m) | CliError::External(m) => {
                f.write_str(m.as_ref())
            }
            CliError::Reported(_, m) => f.write_str(m.as_ref()),
        }
    }
}

impl From<film_render::RenderError> for CliError {
    fn from(e: film_render::RenderError) -> CliError {
        match &e {
            film_render::RenderError::Invalid(_) => CliError::Rejected(e.to_string()),
            film_render::RenderError::NoVideoTrack
            | film_render::RenderError::UnknownAsset(_)
            | film_render::RenderError::Unimplemented(_) => CliError::Usage(e.to_string()),
            _ => CliError::External(e.to_string()),
        }
    }
}

impl From<film_media::MediaError> for CliError {
    fn from(e: film_media::MediaError) -> CliError {
        CliError::External(e.to_string())
    }
}

impl From<std::io::Error> for CliError {
    fn from(e: std::io::Error) -> CliError {
        CliError::External(format!("i/o error: {e}"))
    }
}

impl From<serde_json::Error> for CliError {
    fn from(e: serde_json::Error) -> CliError {
        CliError::Usage(format!("json: {e}"))
    }
}

/// One successful command result, in whichever shape the caller asked for.
pub struct Out {
    json: bool,
}

impl Out {
    pub fn new(json: bool) -> Self {
        Self { json }
    }

    /// Success. `human` is what a person reads; `machine` is what an agent does.
    pub fn ok<T: Serialize>(&self, human: impl std::fmt::Display, machine: T) {
        if self.json {
            let v = serde_json::to_value(&machine).unwrap_or(serde_json::Value::Null);
            println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
        } else {
            println!("{human}");
        }
    }

    /// Success with no payload.
    pub fn done(&self, human: impl std::fmt::Display) {
        if self.json {
            println!("{{\"ok\":true}}");
        } else {
            println!("{human}");
        }
    }

    pub fn fail(&self, err: &CliError, context: serde_json::Value) -> i32 {
        if self.json {
            let v = serde_json::json!({
                "ok": false,
                "kind": err.kind(),
                "exit_code": err.code(),
                "stage": err.stage(),
                "message": err.to_string(),
                "context": context,
            });
            println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
        } else {
            let _ = writeln!(std::io::stderr(), "error: {}", err);
        }
        err.code()
    }

    /// A verdict that carries its own detail.
    ///
    /// The human form prints the full report — every issue, every suggested
    /// value — because that detail is the entire reason the command failed.
    /// Collapsing it to a one-line summary would throw away the part an agent
    /// (or a person) needs in order to act.
    ///
    /// Nothing goes to stderr: the report is the deliverable, and repeating a
    /// one-line version of it there just makes the output look doubled.
    pub fn verdict(
        &self,
        detail: impl std::fmt::Display,
        payload: serde_json::Value,
        err: &CliError,
    ) -> i32 {
        if self.json {
            let mut v = payload;
            if let Some(o) = v.as_object_mut() {
                o.insert("ok".into(), serde_json::Value::Bool(false));
                o.insert("kind".into(), serde_json::Value::String(err.kind().into()));
                o.insert("exit_code".into(), serde_json::Value::from(err.code()));
                o.insert("stage".into(), err.stage().into());
                o.insert("message".into(), serde_json::Value::String(err.to_string()));
            }
            println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
        } else {
            println!("{detail}");
        }
        err.code()
    }
}
