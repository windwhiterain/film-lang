//! Thresholds as a document, rather than as six flags.
//!
//! SPEC C7 puts the agent surface ahead of the human surface, and an agent
//! writes a file more naturally than it types six flags. So the thresholds are
//! one JSON document merged over the defaults, not a spray of CLI options.
//!
//! Every field is optional, so a partial file is legal:
//!
//! ```json
//! { "loudness_tolerance_lu": 2.0 }
//! ```
//!
//! Unknown fields are an **error**, not a shrug. A silently ignored threshold
//! is a gate that did not run while the report says it did — the exact shape of
//! defect this crate exists to prevent, one layer up from the gates themselves.

use crate::gates::{GateOptions, all_gates};
use std::path::Path;

/// Why a gate config could not be used.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("could not read `{path}`: {source}")]
    Read {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("`{path}` is not valid gate config: {source}")]
    Parse {
        path: String,
        #[source]
        source: serde_json::Error,
    },
    /// `serde`'s `deny_unknown_fields` names the key; the CLI adds what it
    /// *is* allowed to contain.
    #[error("`{path}` has a field no gate reads: {detail}")]
    UnknownField { path: String, detail: String },
    #[error("`{path}` names a gate that does not exist: `{name}`. Available: {available}")]
    UnknownGate {
        path: String,
        name: String,
        available: String,
    },
    #[error(
        "`{path}` sets pop_error ({error}) below pop_warn ({warn}), so the cut-pop gate \
         could never reach its error"
    )]
    InvertedPop { path: String, warn: f64, error: f64 },
}

/// A partial set of gate thresholds.
///
/// Absent means "the default stands" — not zero. That distinction is the whole
/// reason the fields are `Option`: a config that sets one threshold must not
/// quietly zero the other five.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateConfig {
    /// Warning threshold for a cut-pop ratio.
    pub pop_warn: Option<f64>,
    /// Error threshold for a cut-pop ratio.
    pub pop_error: Option<f64>,
    /// Seconds of black that count as a fault.
    pub black_min_secs: Option<f64>,
    /// Seconds of frozen picture that count as a fault.
    pub freeze_min_secs: Option<f64>,
    /// Loudness deviation, in LU, that counts as a miss.
    pub loudness_tolerance_lu: Option<f64>,
    /// Treat a marginal caption as an error rather than a warning.
    pub strict_captions: Option<bool>,
    /// Gates to run, replacing the full list rather than adding to it.
    pub run: Option<Vec<String>>,
}

impl GateConfig {
    /// The keys a config file may contain, for an error message that says what
    /// to do instead of only what went wrong.
    pub const FIELDS: &'static [&'static str] = &[
        "pop_warn",
        "pop_error",
        "black_min_secs",
        "freeze_min_secs",
        "loudness_tolerance_lu",
        "strict_captions",
        "run",
    ];

    /// Read a config from JSON text. `path` is only used in errors.
    pub fn from_json(path: &str, text: &str) -> Result<Self, ConfigError> {
        serde_json::from_str(text).map_err(|source| ConfigError::Parse {
            path: path.to_string(),
            source,
        })
    }

    /// Read a config from a file. A missing file is an error rather than an
    /// empty config: `--gate-config` naming a path that is not there is a
    /// typo, and running the defaults instead is the silent wrong answer.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.display().to_string(),
            source,
        })?;
        Self::from_json(&path.display().to_string(), &text)
    }

    /// Merge over `opts`. Fields the file does not mention keep their value.
    ///
    /// `run` **replaces** the gate list when present, matching what `--only`
    /// does, so a config that says `["loudness"]` means the loudness gate and
    /// not "the defaults plus loudness".
    pub fn merge_into(&self, path: &str, opts: &mut GateOptions) -> Result<(), ConfigError> {
        if let Some(v) = self.pop_warn {
            opts.pop_warn = v;
        }
        if let Some(v) = self.pop_error {
            opts.pop_error = v;
        }
        if let Some(v) = self.black_min_secs {
            opts.black_min_secs = v;
        }
        if let Some(v) = self.freeze_min_secs {
            opts.freeze_min_secs = v;
        }
        if let Some(v) = self.loudness_tolerance_lu {
            opts.loudness_tolerance_lu = v;
        }
        if let Some(v) = self.strict_captions {
            opts.strict_captions = v;
        }
        if let Some(list) = &self.run {
            let known = all_gates();
            for g in list {
                if !known.iter().any(|k| k.eq_ignore_ascii_case(g)) {
                    return Err(ConfigError::UnknownGate {
                        path: path.to_string(),
                        name: g.clone(),
                        available: known.join(", "),
                    });
                }
            }
            opts.run = list.clone();
        }
        if opts.pop_error < opts.pop_warn {
            return Err(ConfigError::InvertedPop {
                path: path.to_string(),
                warn: opts.pop_warn,
                error: opts.pop_error,
            });
        }
        Ok(())
    }

    /// Load a file and merge it over `opts` in one step.
    pub fn apply_file(path: &Path, opts: &mut GateOptions) -> Result<(), ConfigError> {
        let cfg = Self::load(path)?;
        cfg.merge_into(&path.display().to_string(), opts)
    }
}
