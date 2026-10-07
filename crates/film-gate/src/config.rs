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
    /// A threshold outside the domain its gate compares in.
    ///
    /// Same failure shape as an unknown field: the document parses, the gate
    /// does not do what it says, and the report reads as a pass. `-1` on a
    /// tolerance means the comparison is never true and the gate is silent for
    /// ever; `1e400` parses to infinity and the comparison is permanently
    /// false; `-1` on a minimum-seconds threshold fires the gate on every
    /// frame.
    #[error("`{path}` sets `{field}` to {value}, which is not a {domain}")]
    OutOfDomain {
        path: String,
        field: &'static str,
        value: f64,
        /// What the field would have to be, in words.
        domain: &'static str,
    },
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
    ///
    /// A leading UTF-8 BOM is stripped rather than rejected. `serde_json`
    /// reports it as "expected value at line 1 column 1", which says nothing
    /// about the cause, and a BOM is what `Set-Content -Encoding UTF8` and
    /// several editors write by default — so refusing it would fail a
    /// perfectly good document with a message pointing nowhere.
    pub fn from_json(path: &str, text: &str) -> Result<Self, ConfigError> {
        serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(text)).map_err(|source| {
            ConfigError::Parse {
                path: path.to_string(),
                source,
            }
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
        // Merged into a copy and committed at the end. `InvertedPop` is
        // relational — it can only be decided once *every* threshold is in
        // place — so a document that fails it would otherwise already have
        // written the fields that came before the offending one. A config that
        // does not apply must not apply halfway.
        let mut next = opts.clone();

        // Checked before anything is written into `next`.
        for (field, value) in self.durations() {
            check_non_negative(path, field, value)?;
        }
        for (field, value) in self.ratios() {
            check_ratio(path, field, value)?;
        }

        if let Some(v) = self.pop_warn {
            next.pop_warn = v;
        }
        if let Some(v) = self.pop_error {
            next.pop_error = v;
        }
        if let Some(v) = self.black_min_secs {
            next.black_min_secs = v;
        }
        if let Some(v) = self.freeze_min_secs {
            next.freeze_min_secs = v;
        }
        if let Some(v) = self.loudness_tolerance_lu {
            next.loudness_tolerance_lu = v;
        }
        if let Some(v) = self.strict_captions {
            next.strict_captions = v;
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
            next.run = list.clone();
        }
        if next.pop_error < next.pop_warn {
            return Err(ConfigError::InvertedPop {
                path: path.to_string(),
                warn: next.pop_warn,
                error: next.pop_error,
            });
        }

        *opts = next;
        Ok(())
    }

    /// Every threshold this document sets, paired with the key that set it.
    ///
    /// Enumerated rather than reflected so that adding a field without adding
    /// it here is a visible omission, and so each field can be tested on its
    /// own — a test that loops over a list would pass on a list it forgot.
    fn durations(&self) -> [(&'static str, Option<f64>); 3] {
        [
            ("black_min_secs", self.black_min_secs),
            ("freeze_min_secs", self.freeze_min_secs),
            ("loudness_tolerance_lu", self.loudness_tolerance_lu),
        ]
    }

    /// The two cut-pop thresholds, which are ratios rather than durations.
    fn ratios(&self) -> [(&'static str, Option<f64>); 2] {
        [("pop_warn", self.pop_warn), ("pop_error", self.pop_error)]
    }

    /// Load a file and merge it over `opts` in one step.
    pub fn apply_file(path: &Path, opts: &mut GateOptions) -> Result<(), ConfigError> {
        let cfg = Self::load(path)?;
        cfg.merge_into(&path.display().to_string(), opts)
    }
}

/// A duration or a tolerance: finite, and not negative.
///
/// **Bounded above only by finiteness.** A very large minimum-seconds is a
/// policy someone might genuinely mean — "only call a two-hour freeze a fault"
/// — and the report says what limit was in force, so it cannot be mistaken for
/// a gate that passed. A *negative* one has no reading at all: it makes every
/// span look like a fault, or, on a tolerance, makes the gate permanently
/// silent.
///
/// `is_finite` is checked even though `serde_json` currently rejects `1e400`
/// as "number out of range" before this runs. The rejection is real but it is
/// serde's message, it says nothing about which threshold, and it is not
/// contract — a parser that hands back infinity is the case this guards.
fn check_non_negative(
    path: &str,
    field: &'static str,
    value: Option<f64>,
) -> Result<(), ConfigError> {
    let Some(value) = value else { return Ok(()) };
    if !value.is_finite() || value < 0.0 {
        return Err(ConfigError::OutOfDomain {
            path: path.to_string(),
            field,
            value,
            domain: "finite number of seconds or LU, zero or more",
        });
    }
    Ok(())
}

/// A cut-pop threshold: a fraction of the local peak, so `0.0..=1.0`.
///
/// **Bounded above at 1.0, unlike the durations.** `analyse_pcm` computes
/// `worst_step / peak_amplitude`, which cannot exceed 1 by construction, so a
/// ratio above 1 is not a lenient policy — it is a gate whose warning can
/// never fire and whose error fires on any splice. Rejecting it says so at the
/// config instead of leaving the numbers in a report where nobody reads them.
fn check_ratio(path: &str, field: &'static str, value: Option<f64>) -> Result<(), ConfigError> {
    let Some(value) = value else { return Ok(()) };
    if !value.is_finite() || !(0.0..=1.0).contains(&value) {
        return Err(ConfigError::OutOfDomain {
            path: path.to_string(),
            field,
            value,
            domain: "ratio of peak amplitude, between 0 and 1",
        });
    }
    Ok(())
}
