//! Frame sequences: the pattern the files support, and a refusal when they do not.
//!
//! # What this is for
//!
//! A numbered sequence is spelled in the IR as a printf pattern — `render/frame_%05d.png`
//! — and the files on disk are the only authority on what that pattern means. Two
//! things have to be recovered from them, and both are silent failures rather than
//! errors. Measured on ffmpeg 9.0.2:
//!
//! - A pattern matching no file produces an **empty render and exit code 0**.
//! - A hole in the numbering **truncates the sequence**: nineteen files numbered
//!   1-10 and 12-20 render as ten frames, exit code 0.
//!
//! Both are the failure class SPEC §7.1 is a list of — the tool reports success
//! without having done the work — so the check happens here, before ffmpeg is
//! started, and it names the frame that is missing.
//!
//! # The image2 demuxer survives
//!
//! It is worth being explicit, because reading the images in this crate was
//! considered and rejected on measurement, not taste. Decoding a PNG or a JPEG is
//! an inflate or a DCT plus an IDCT, plus every colour profile those formats can
//! carry; reimplementing that to avoid four arguments on a command line would
//! trade one well-tested decoder for an untested one and make the *colour*
//! boundary — SPEC C15, the one that says chroma subsampling must never enter
//! the compositor — the place where the project has least evidence. So ffmpeg
//! still reads the pixels, and what changed is that it is no longer **trusted**:
//!
//! - the completeness check is ours, runs first, and refuses by name;
//! - the input options are placed **before** `-i`, where the demuxer reads them
//!   (after it they are output options, the demuxer falls back to 25 fps, and a
//!   declared 24 fps sequence renders at the wrong length with nothing failing);
//! - the corrected pattern width reaches the `-i` argument itself, not just
//!   `-start_number` — `%05d` against files named `frame_1` matches nothing;
//! - and if the demuxer still ends early, [`crate::decode`] already raises
//!   `SourceTooShort` rather than returning a short render.
//!
//! So the guarantee does not move to a place where the demuxer is gone; it moves
//! to the only place it can be enforced, which is before the demuxer runs.
//!
//! # The span checked is the span used
//!
//! A hole outside the range the clips actually read is not this render's problem.
//! A sequence rendered in several passes and trimmed in the middle is a
//! legitimate thing to have, and refusing it would be refusing a valid film for a
//! frame no shot references.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use film_ir::{Fps, Frame};

use crate::ExecError;
use crate::plan::{Layer, Plan};

/// One frame-sequence asset, resolved from the files on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SequenceInput {
    /// The plan's asset id, which is how [`crate::decode`] looks this up.
    pub asset_id: String,
    /// The pattern rebuilt from the files, not the one the IR spelled.
    pub pattern: PathBuf,
    /// The first index the pattern matches, so the demuxer starts on a real file.
    pub start: u64,
    /// The rate the demuxer is told, from the IR.
    pub rate: Fps,
}

impl SequenceInput {
    /// The **input** options, which must precede the `-i` they belong to.
    ///
    /// All three of them are input options, and that is the whole content of the
    /// function: placed after `-i` they are read as *output* options, the
    /// demuxer silently falls back to 25 fps, and the render comes out at the
    /// wrong length with exit code 0.
    pub fn input_args(&self) -> Vec<String> {
        vec![
            "-f".into(),
            film_media::IMAGE2_DEMUXER.into(),
            "-framerate".into(),
            self.rate.to_string(),
            "-start_number".into(),
            self.start.to_string(),
        ]
    }

    /// Is this asset actually on disk, or is it a pattern that matches nothing?
    ///
    /// A pattern never exists as a file, so the ordinary `is_file` check every
    /// other asset gets is not a valid question here; the resolved pattern and a
    /// non-empty index set are.
    pub fn exists(&self) -> bool {
        self.pattern.exists() || self.start > 0
    }
}

/// Resolve and verify every frame-sequence asset the plan reads.
///
/// Returns one entry per distinct sequence asset. Assets that are not sequences
/// are absent from the map rather than mapped to an empty input, so a caller
/// that looks an asset up has to distinguish "not a sequence" from "a sequence
/// with no options", which are different facts.
///
/// This is **I/O**: it reads the directory. [`crate::plan::Plan::compile`]
/// deliberately does not, which is what keeps a plan a pure function of the IR
/// and `--plan-only` a dry run that never lies about whether a file is readable.
pub fn resolve(plan: &Plan, root: &Path) -> Result<HashMap<String, SequenceInput>, ExecError> {
    let mut out: HashMap<String, SequenceInput> = HashMap::new();
    for layer in &plan.layers {
        if layer.asset_kind != film_ir::MediaKind::FrameSequence {
            continue;
        }
        if out.contains_key(&layer.asset_id) {
            continue;
        }
        out.insert(layer.asset_id.clone(), resolve_one(plan, layer, root)?);
    }
    Ok(out)
}

/// Resolve and verify one sequence asset, given the layer that first used it.
fn resolve_one(plan: &Plan, layer: &Layer, root: &Path) -> Result<SequenceInput, ExecError> {
    let full = root.join(&layer.asset_path);
    let name = full
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string();
    let Some((prefix, suffix)) = split_printf(&name) else {
        return Err(problem(
            &layer.asset_id,
            &layer.asset_path,
            &format!(
                "`{name}` is not a printf pattern. A frame sequence is spelled like \
                 `frame_%05d.png`, where the digits stand in for the frame number."
            ),
        ));
    };
    let dir = full.parent().map(Path::to_path_buf).unwrap_or_default();
    // The width is re-derived from the files, not trusted from the pattern: a
    // corrected width has to reach the `-i` argument itself, and that is only
    // possible if it is read from the same place the `-i` is built from.
    let found = film_media::resolve_pattern(&dir, &prefix, &suffix, declared_width(&name));

    if found.indices.is_empty() {
        return Err(problem(
            &layer.asset_id,
            &layer.asset_path,
            &format!(
                "no file in {} matches `{}`",
                dir.display(),
                found.pattern.display()
            ),
        ));
    }

    if let Some((lo, hi)) = used_span(plan, &layer.asset_id, found.start) {
        let missing: Vec<u64> = (lo..=hi).filter(|i| !found.indices.contains(i)).collect();
        if !missing.is_empty() {
            return Err(problem(
                &layer.asset_id,
                &layer.asset_path,
                &format!(
                    "frame{} {} missing from the used range {lo}..={hi}. ffmpeg's image2 \
                     demuxer stops at the first hole, so this shot would render short with \
                     no error. Restore the file{} or trim the clip to end at frame {}.",
                    if missing.len() == 1 { "" } else { "s" },
                    describe(&missing),
                    if missing.len() == 1 { "" } else { "s" },
                    missing[0] - found.start,
                ),
            ));
        }
    }

    Ok(SequenceInput {
        asset_id: layer.asset_id.clone(),
        pattern: found.pattern,
        start: found.start,
        rate: layer.asset_fps,
    })
}

/// The range of sequence indices the layers on this asset actually read.
///
/// `src_out` is an exclusive out-point, so the last index a layer reaches is
/// `src_out - 1`. Counting it as inclusive asks for a frame one past the end
/// and reports it missing, which is the same class of bug as the one above.
///
/// `None` when no layer uses the asset, so a stale entry does not fail a render
/// that does not depend on it.
fn used_span(plan: &Plan, asset_id: &str, first_index: u64) -> Option<(u64, u64)> {
    let mut lo = u64::MAX;
    let mut hi = 0u64;
    let mut any = false;
    for layer in plan.layers.iter().filter(|l| l.asset_id == asset_id) {
        any = true;
        lo = lo.min(first_index + layer.src_in.0.max(0) as u64);
        hi = hi.max(first_index + (layer.src_out.0 - 1).max(0) as u64);
    }
    any.then_some((lo, hi))
}

/// A missing-index list short enough to read: `11` alone, or `11, 12, 13`.
fn describe(indices: &[u64]) -> String {
    const SHOWN: usize = 8;
    if indices.len() <= SHOWN {
        return indices
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(", ");
    }
    format!(
        "{} through {} ({} more)",
        indices[0],
        indices[indices.len() - 1],
        indices.len() - SHOWN
    )
}

fn problem(asset: &str, pattern: &str, detail: &str) -> ExecError {
    ExecError::SequenceProblem {
        asset: asset.to_string(),
        pattern: pattern.to_string(),
        problem: detail.to_string(),
    }
}

/// Split `frame_%05d.png` into `("frame_", ".png")`.
///
/// The width is deliberately not returned here: `%05d` spells it as a zero-padded
/// field, so the digits after the `%` are `05` — a fill flag plus a width, not a
/// two-digit width.
pub fn split_printf(name: &str) -> Option<(String, String)> {
    let start = name.find('%')?;
    let rest = &name[start + 1..];
    let spec: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '0')
        .collect();
    let after = &rest[spec.len()..];
    if !after.starts_with('d') && !after.starts_with('i') {
        return None;
    }
    Some((name[..start].to_string(), after[1..].to_string()))
}

/// The width a pattern spells, e.g. `%05d` -> 5, `%d` -> `None`.
///
/// `%05d` is a fill flag `0` plus a width `5`. A bare `%d` places no bound on the
/// width, which is reported as `None` so the files decide.
pub fn declared_width(pattern: &str) -> Option<usize> {
    let start = pattern.find('%')?;
    let mut rest = &pattern[start + 1..];
    let flags = rest
        .chars()
        .take_while(|c| matches!(c, '-' | '+' | ' ' | '#' | '0'))
        .count();
    rest = &rest[flags..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse().ok()
}

/// The first source frame a sequence layer reads, for a report.
pub fn first_index(input: &SequenceInput) -> Frame {
    Frame(input.start as i64)
}
