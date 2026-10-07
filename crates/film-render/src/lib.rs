//! `film-render` — compiling a Film into a deterministic FFmpeg invocation.
//!
//! An agent produces IR; this crate turns IR into arguments and runs them. The
//! translation is pure and total: same IR plus same ffmpeg build gives the same
//! bytes, which is what makes the gates in `film-gate` meaningful and the
//! edits in `film-ir` reviewable.

pub mod animate;
pub mod captions;
pub mod colour;
pub mod graph;
pub mod numeric;
pub mod sequence_input;

use film_ir::validate::Report;
use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    /// The IR is structurally invalid. Rendering it would produce a file that
    /// is wrong in a way nobody can trace back to a specific mistake.
    #[error("the film does not validate:\n{0}")]
    Invalid(#[from] Report),

    #[error("no usable video track: every video track is missing or empty")]
    NoVideoTrack,

    #[error("clip references unknown asset `{0}`")]
    UnknownAsset(String),

    #[error("not implemented in v0.1: {0}")]
    Unimplemented(String),

    #[error("{message}")]
    EncoderUnavailable {
        message: String,
        encoder: String,
        alternative: Option<String>,
        available: Vec<String>,
    },

    #[error("ffmpeg reported success but wrote no usable output at {0}")]
    SilentNoOutput(PathBuf),

    /// A frame sequence on disk does not match what the IR says it is.
    ///
    /// A separate variant because the failure is never reported by ffmpeg: the
    /// image2 demuxer either matches nothing and yields an empty render, or
    /// stops at the first missing index and yields a short one. Both exit 0.
    #[error("frame sequence `{asset}`: {problem}\n  pattern: {pattern}")]
    SequenceProblem {
        asset: String,
        pattern: String,
        problem: String,
    },

    #[error(transparent)]
    Media(#[from] film_media::MediaError),

    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}

pub use animate::{
    Expr, Lowered, MAX_TOKENS, Span, expression, is_exact_in_span, literal, localize, lower_curve,
    rebase, union_spans,
};
pub use graph::{
    PEAK_BUDGET_MB, RenderPlan, RenderReport, Segment, chains_per_pass, escape_filter_path,
    predicted_peak_mb, plan, render,
};
