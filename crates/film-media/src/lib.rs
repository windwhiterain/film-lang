//! `film-media` — measuring a file, and showing it to an agent.
//!
//! Everything here wraps ffmpeg/ffprobe. There is no VLM and no model: the
//! point of this crate is to hand the material to a vision-capable agent in a
//! form it can read (a labelled contact sheet, a frame, a filmstrip) and to
//! take measurements that are numbers rather than opinions.

pub mod contact;
pub mod detect;
pub mod encoder;
pub mod exec;
pub mod probe;
pub mod sequence;

pub use contact::{
    SheetInfo, SheetMode, SheetOptions, contact_sheet, cut_points, filmstrip, grab_frame,
};
pub use detect::{
    BLACK_FRAME_RATIO, BLACK_ZERO_LUMA, Span, blackdetect_filter, close_shots, detect_black,
    detect_freeze, detect_shots, detect_silence, measure_loudness, parse_ebur128, parse_silence,
    parse_span_lines, shots_from_bounds,
};
pub use encoder::{
    available_encoders, codec_key, encoder_works, encoder_works_with, same_codec_peers,
    substitute_candidates, substitute_for, working_substitute_for,
};
pub use exec::{MediaError, run, run_bytes, run_for_stderr, tool_path};
pub use probe::{colour_of, probe, probe_raw, stream_durations};
pub use sequence::{
    IMAGE2_DEMUXER, SequenceMatch, SequenceScan, probe_sequence, resolve_pattern, scan_sequence,
    sequence_pattern,
};
