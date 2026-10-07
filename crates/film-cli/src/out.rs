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
    ///
    /// # The vocabulary
    ///
    /// Closed set. `null` means the failure never reached a stage: bad
    /// arguments, a file that is not there, a missing ffmpeg. Anything an
    /// agent might act on carries the stage that produced it.
    ///
    /// | stage | command | what happened | the exit code |
    /// |---|---|---|---|
    /// | `validate` | `film-lang validate` | the IR has errors; nothing was rendered | 1 |
    /// | `check` | `film-lang check` | same, with the projection | 1 |
    /// | `run:check` | `film-lang run` | the IR has errors; stopped before planning | 1 |
    /// | `run:render` | `film-lang run` | ffmpeg or the media failed; **no file was written** | 3 or 1 |
    /// | `run:gate` | `film-lang run` | the render succeeded and a gate rejected it | 1 |
    /// | `gate` | `film-lang gate` | a gate rejected an existing file | 1 |
    ///
    /// `run:render` is the row that used to be missing. It propagated with
    /// `stage: null`, which made "the render never ran" indistinguishable from
    /// "ffmpeg is not installed" — and the second is fixed by installing a
    /// tool while the first is fixed by editing a film. The exit code still
    /// comes from the underlying [`Self::code`], because `ToolMissing` is a
    /// usage of the machine and a bad asset id is a fault in the document.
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

impl From<film_media::MediaError> for CliError {
    fn from(e: film_media::MediaError) -> CliError {
        CliError::External(e.to_string())
    }
}

/// `film_exec::ExecError` -> an exit code and an exit code's meaning.
///
/// Three rows, and the line between them is **who can act on it**:
///
/// | exit | meaning | variants |
/// |---|---|---|
/// | 2 usage | the request named something that cannot be a number | `BadScale` |
/// | 1 rejected | the film as written cannot be rendered | the document and its media |
/// | 3 external | a tool or a file got in the way | `ToolMissing`, `ToolFailed`, `Io` |
///
/// `UnknownAsset` is in the second row, not the first, which is where the old
/// `RenderError` mapping put it: it names a clip **in the document**, and a
/// document that will not render is a result — `film-lang check` reports the
/// same class of problem at exit 1. A mistyped asset id on `film-lang look` is
/// still usage, because there the id came from the command line and the CLI
/// refuses it before any of this runs.
///
/// The advice is one line each and only where an action exists. A refusal
/// without a next step is half a message.
fn exec_verdict(e: &film_exec::ExecError) -> (i32, Option<&'static str>) {
    use film_exec::ExecError::{
        BadScale, Io, NoVideoTrack, SequenceProblem, SourceTooShort, ToolFailed, ToolMissing,
        Unimplemented, UnknownAsset,
    };
    match e {
        // ---- external: ffmpeg, or the filesystem, is what failed.
        ToolMissing(_) => (
            exit::EXTERNAL,
            Some(
                "install ffmpeg, or point FILM_LANG_FFMPEG at it; `film-lang doctor` reports what this machine has",
            ),
        ),
        ToolFailed { .. } => (
            exit::EXTERNAL,
            Some(
                "the diagnostics above are ffmpeg's own; `film-lang doctor` says whether it can run at all",
            ),
        ),
        // A pipe ffmpeg closed early, a path that is not there. Never advice
        // about the film: the document said nothing wrong, and a suggestion that
        // blames it sends the reader to edit a file that does not need editing.
        Io(_) => (exit::EXTERNAL, None),

        // ---- usage: a number this tool was asked to compute is not a number.
        // `Scale::new` is the only place this is raised, and the CLI only calls it
        // for `--scale`, so this is a mistyped argument and nothing else.
        BadScale { .. } => (
            exit::USAGE,
            Some("a scale is a positive rational: `1/2`, `1/4`, `1/6`"),
        ),

        // ---- rejected: the film, or the media it names, will not render.
        UnknownAsset { .. } => (
            exit::REJECTED,
            Some(
                "register it with `film-lang asset add <file> --id <asset>`, or point the clip at an asset that exists",
            ),
        ),
        NoVideoTrack => (
            exit::REJECTED,
            Some("every video track is muted or empty; put a clip on an unmuted video track"),
        ),
        SequenceProblem { .. } => (
            exit::REJECTED,
            Some(
                "the files on disk are not the sequence the IR names; re-add the asset with `--sequence`",
            ),
        ),
        SourceTooShort { .. } => (
            exit::REJECTED,
            Some(
                "the source is shorter than the clip's out-point; lower `src_out` or re-add the asset",
            ),
        ),
        Unimplemented { .. } => (
            exit::REJECTED,
            Some("the plan's `notes` list what this phase does not do"),
        ),

        // Every remaining variant is about the film as written: a speed that is
        // not positive, a clip that ends past the ledger, a transition with
        // nothing to transition from, an audio bed the mix cannot accept.
        _ => (
            exit::REJECTED,
            Some(
                "the film as written cannot be rendered; `film-lang check` reports the structural ones before a render is attempted",
            ),
        ),
    }
}

impl From<film_exec::ExecError> for CliError {
    fn from(e: film_exec::ExecError) -> CliError {
        let (code, advice) = exec_verdict(&e);
        let message = match advice {
            Some(advice) => format!("{e}\n  {advice}"),
            None => e.to_string(),
        };
        match code {
            exit::USAGE => CliError::Usage(message),
            exit::REJECTED => CliError::Rejected(message),
            _ => CliError::External(message),
        }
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
