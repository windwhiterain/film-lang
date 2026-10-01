//! `film-ir` — the film-lang intermediate representation.
//!
//! One `Film` document is the whole contract between an agent and the
//! renderer. The agent writes it; `film-render` reads it; nothing else is
//! allowed to know what an ffmpeg filter string looks like.
//!
//! Three properties are load-bearing, and everything here serves them:
//!
//! * **Frame-exact.** [`Frame`] is the only time unit in a `Film`.
//! * **Statically checkable.** [`validate`] is pure — no I/O, no clock.
//! * **Self-describing.** [`schema`] emits a JSON Schema an agent can read
//!   before it writes anything.

pub mod model;
pub mod schema;
pub mod time;
pub mod validate;

pub use model::{
    Asset, AudioTarget, CaptionBody, CaptionPosition, CaptionStyle, Clip, Film, Filter, MediaInfo,
    MediaKind, Meta, Output, Rights, Shot, Track, TrackKind, Transition, SCHEMA_VERSION,
};
pub use time::{Frame, Fps, FpsError, TimeParseError, parse_time};
pub use validate::{Issue, Report, Severity, clip_len, validate};
