//! `film-gate` — deterministic quality gates.
//!
//! A gate here is a function from a rendered file to a list of numbers with
//! limits attached. Nothing consults a language model, nothing asks whether a
//! result "looks good", and every finding names the value that tripped it.
//!
//! That is what makes the output useful in three places a human opinion is not:
//! a test, a CI job, and a benchmark score.

pub mod config;
pub mod gates;
pub mod profile;

use film_ir::{Film, Severity, validate};
use gates::GateLimits;
use serde_json::json;
use std::path::Path;

/// Everything a gate run produced.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct GateReport {
    pub output: String,
    pub profile: String,
    /// The thresholds and the window this run was held to. A verdict without
    /// these cannot be replayed.
    pub limits: GateLimits,
    pub findings: Vec<Finding>,
    pub error_count: usize,
    pub warning_count: usize,
    /// Gates that were requested but could not run, and why.
    pub skipped: Vec<String>,
}

impl GateReport {
    pub fn passed(&self) -> bool {
        self.error_count == 0
    }

    pub fn to_json(&self) -> serde_json::Value {
        json!({
            "output": self.output,
            "profile": self.profile,
            "limits": self.limits,
            "passed": self.passed(),
            "error_count": self.error_count,
            "warning_count": self.warning_count,
            "findings": self.findings.iter().map(|f| f.to_json()).collect::<Vec<_>>(),
            "skipped": self.skipped,
        })
    }

    pub fn render(&self) -> String {
        if self.findings.is_empty() && self.skipped.is_empty() {
            return format!("all gates passed for {}", self.output);
        }
        let mut s = String::new();
        for f in &self.findings {
            let tag = match f.severity {
                Severity::Error => "FAIL",
                Severity::Warning => "WARN",
            };
            let at = f
                .timecode
                .as_ref()
                .map(|t| format!(" @ {t}"))
                .unwrap_or_default();
            s.push_str(&format!("{tag} [{}]{at} {}\n", f.gate, f.message));
            s.push_str(&format!("       fix: {}\n", f.fix));
        }
        for k in &self.skipped {
            s.push_str(&format!("SKIP {k}\n"));
        }
        s.push_str(&format!(
            "\n{} error(s), {} warning(s)",
            self.error_count, self.warning_count
        ));
        s
    }
}

/// Static IR checks, reported as findings so one report covers both halves.
pub fn ir_findings(film: &Film) -> Vec<Finding> {
    validate(film)
        .issues
        .iter()
        .map(|i| Finding {
            gate: "ir".to_string(),
            severity: i.severity,
            at: None,
            timecode: None,
            measured: None,
            limit: None,
            message: format!("[{}] {}", i.code, i.message),
            fix: i.fix.clone(),
        })
        .collect()
}

/// Run the IR gate plus every requested media gate.
///
/// A gate that cannot run reports itself in `skipped` rather than passing
/// silently: a check that did not happen must never look like a check that
/// found nothing.
pub fn run(
    film: &Film,
    output: &Path,
    opts: &GateOptions,
) -> Result<GateReport, film_media::MediaError> {
    let mut findings = ir_findings(film);
    let mut skipped: Vec<String> = Vec::new();

    if opts.runs("cut_pop") {
        findings.extend(gates::cut_pop_gate(film, output, opts));
    }
    if opts.runs("black_frame") {
        match gates::black_gate(film, output, opts) {
            Ok(f) => findings.extend(f),
            Err(e) => skipped.push(format!("black_frame: {e}")),
        }
    }
    if opts.runs("freeze_frame") {
        match gates::freeze_gate(film, output, opts) {
            Ok(f) => findings.extend(f),
            Err(e) => skipped.push(format!("freeze_frame: {e}")),
        }
    }
    if opts.runs("caption_safe") {
        findings.extend(gates::caption_gate(film, opts));
    }
    if opts.runs("loudness") {
        match gates::loudness_gate(film, output, opts) {
            Ok(f) => findings.extend(f),
            Err(e) => skipped.push(format!("loudness: {e}")),
        }
    }
    if opts.runs("av_drift") {
        match gates::av_drift_gate(film, output) {
            Ok(f) => findings.extend(f),
            Err(e) => skipped.push(format!("av_drift: {e}")),
        }
    }

    findings.sort_by(|a, b| {
        a.severity
            .cmp(&b.severity)
            .then_with(|| a.gate.cmp(&b.gate))
            .then_with(|| a.at.map(|f| f.0).cmp(&b.at.map(|f| f.0)))
            .then_with(|| a.message.cmp(&b.message))
    });

    let error_count = findings
        .iter()
        .filter(|f| f.severity == Severity::Error)
        .count();
    let warning_count = findings.len() - error_count;

    Ok(GateReport {
        output: output.display().to_string(),
        profile: opts.profile.name.to_string(),
        limits: opts.limits(),
        findings,
        error_count,
        warning_count,
        skipped,
    })
}

pub use config::{ConfigError, GateConfig};
pub use gates::{Finding, GateOptions, all_gates, analyse_pcm, cut_pop_gate, read_pcm};
pub use profile::{PROFILES, Profile, SafeArea, profile_by_name};
