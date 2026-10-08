//! `film-ir` — the film-lang intermediate representation.
//!
//! One `Film` document is the whole contract between an agent and the
//! renderer. The agent writes it; `film-exec` compiles it and renders it. No
//! crate turns it into an ffmpeg filter string, because nothing downstream of
//! the compositor speaks that language.
//!
//! Three properties are load-bearing, and everything here serves them:
//!
//! * **Frame-exact.** [`Frame`] is the only time unit in a `Film`.
//! * **Statically checkable.** [`validate`] is pure — no I/O, no clock.
//! * **Self-describing.** [`schema`] emits a JSON Schema an agent can read
//!   before it writes anything.

pub mod anim;
pub mod model;
pub mod schema;
pub mod time;
pub mod validate;

pub use anim::{Curve, Interp, KeyValue, Timebase};
pub use model::{
    Asset, AudioTarget, BlendMode, CaptionBody, CaptionPosition, CaptionStyle, Clip, ColourMatrix,
    ColourRange, CropCurve, Film, Filter, Grade, KELVIN_MAX, KELVIN_MIN, Knob, MediaInfo,
    MediaKind, Meta, Motion, Output, Pivot, REFERENCE_KELVIN, Rights, SCHEMA_VERSION, Shot, Siting,
    SourceColour, Speed, Track, TrackKind, Transition,
};
pub use time::{Fps, FpsError, Frame, TimeParseError, parse_time};
pub use validate::{Issue, Report, Severity, clip_len, validate};
