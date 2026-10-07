//! Colour science: the only place in the compositor that knows what a colour is.
//!
//! SPEC C14 makes film-lang responsible for resampling quality, which in practice
//! means this module replaced a codec's filter engine, and SPEC C15 keeps chroma
//! subsampling out of the compositor. Those two constraints are the reason the
//! surface is split the way it is:
//!
//! * [`space`] — what domain the compositor's arithmetic happens in. Declared in
//!   the IR, never read from the environment, because the same IR has to render
//!   the same pixels on two machines (SPEC C3).
//! * [`matrix`] — YUV to RGB, with the matrix, the code range and the chroma
//!   siting as three separate named choices. None of the three can be recovered
//!   from a sample, so all three must be stated.
//! * [`resample`] — one coordinate mapping and a kernel chosen from the scale
//!   ratio.
//!
//! **Full chroma only.** Nothing here takes a subsampled plane except
//! [`resample::upconvert_chroma_row`], which is the decode boundary's business
//! and not the compositor's. A 4:2:0 path would have to answer the siting
//! question in a second place, and two places that can answer it is one too many.
//!
//! The suite in `crates/film-exec/tests/colour.rs` pins all of this against
//! closed-form values derived on paper, not against another implementation and not
//! against ffmpeg. That is the point of the module: since Phase 1 there is no
//! oracle left behind us, so a wrong coefficient can no longer be discovered by
//! comparing two wrong paths. Every expected value in that file is either a
//! literal that can be checked against a published matrix table or an expression
//! written out from the published constants, and never a number read back out of
//! this code.

mod matrix;
mod resample;
mod space;

pub use matrix::{ChromaSiting, Range, Rgb, Yuv, YuvMatrix};
pub use resample::{
    BilinearAddress, Kernel, area_sample, bilinear_sample, kernel_for, resample_plane,
    resample_row, source_coordinate, upconvert_chroma_row,
};
pub use space::{WorkingSpace, linear_to_srgb, quantize_code, srgb_to_linear};
