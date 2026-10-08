//! `film-exec` — the frame-level compositor.
//!
//! One function, with different arguments, is the whole execution model:
//!
//! ```text
//! render(frames: Range<Frame>) -> impl Iterator<Item = Canvas>
//! ```
//!
//! | output | call |
//! |---|---|
//! | delivery | `render(0..total)` at 1.0x |
//! | preview contact sheet | `render(a..b)` at 0.25x |
//! | cut-neighbourhood triptych | `render(a-1..b+1)` at 0.5x |
//!
//! That is SPEC C13, and it is not a convention that reviewers are trusted to
//! uphold: [`Renderer::frames`] is the only way to obtain a frame, so a preview
//! cannot diverge from delivery even by accident. [`render`] is the same function
//! under the name the SPEC uses.
//!
//! # Why pull-based
//!
//! The old renderer emitted one `-filter_complex` per film. FFmpeg allocates a
//! frame pool per filter link when it configures the graph, so peak memory was
//! `O(link count)` — measured at 7813 MB for one film — and an over-long animated
//! shot could not be split at all, because splitting it meant cutting the shot.
//! Pulling removes the class: frame *N* is computed on demand, and only the layers
//! alive at *N* exist at any moment. Peak memory is `O(live layers)`, which does
//! not move with film length, shot count or keyframe count.
//!
//! That claim is only true if it is enforced, so it is enforced in three places
//! and pinned by tests in `crates/film-exec/tests/`:
//!
//! * [`decode`] — one subprocess per live source, feeding a **bounded** channel.
//!   An unbounded queue would let a reader thread drain the whole asset into RAM
//!   and the premise would be false while the code still looked right.
//! * [`schedule`] — the active set comes from an event cursor, not a scan.
//! * [`ledger`] — the arithmetic is `i128`, so a long film cannot accumulate
//!   error either. Peak memory and accumulated error are the same failure in
//!   different units.
//!
//! # The frame ledger
//!
//! A preview of `[a, b)` does not start at timeline frame zero. Every [`Canvas`]
//! therefore carries the timeline frame it is ([`Canvas::timeline`]), and
//! [`ledger::FrameLedger::origin`] is the window's `frame_origin`. A consumer that
//! wants to know which frame of the film it is holding has to read it, because
//! counting is wrong — and counting is exactly how the old range render reported
//! every quality-gate finding at a plausible-looking, entirely incorrect
//! timecode.
//!
//! # Module layout
//!
//! | module | what it decides |
//! |---|---|
//! | [`plan`] | IR -> resolved layers, z-order, geometry, source mapping, joins. Pure. |
//! | [`ledger`] | exact integer time arithmetic, and `frame_origin` |
//! | [`schedule`] | frame -> active layer set, by event cursor |
//! | [`property`] | one animated scalar, and the cursor that walks it |
//! | [`geom`] | the composition order, the pivot, the crop, the finish |
//! | [`grade`] | brightness, contrast, saturation, gamma, exposure, temperature |
//! | [`blend`] | compositing modes, opacity, and the weight a transition puts on a layer |
//! | [`decode`] | ffmpeg as a codec: subprocess, bounded channel, chroma boundary |
//! | [`encode`] | ffmpeg as a codec: subprocess, bitexact flags |
//! | [`captions`] | a caption track as cues and an ASS document |
//! | [`captions::rasteriser`] | that document as pixels: libass, one overlay per frame |
//! | [`render`] | the pull loop |
//! | [`preview`] | contact sheets and drafts: the same frames, fewer of them |
//! | [`audio`] | the whole sound path in the f64 sample domain, before encoding |
//! | [`colour`] | what a colour is: working space, matrix, range, siting, resampling |
//! | [`numeric`] | which number each frame gets: canvas, rounding, timebase, tempo staging |
//!
//! # Audio happens before encoding (SPEC C16)
//!
//! Every audio decision the old renderer spelled as an ffmpeg filter — `atrim`,
//! `atempo`, `adelay`, `amix`, `loudnorm`, `volume`, `afade` — is now made here,
//! on samples, in `f64`, and ffmpeg is left with the codec. [`audio::mix`] sums;
//! it never averages, because `amix normalize=1` divides by the number of
//! *currently active* inputs and that produced a measured **+37.9 dB level ramp**
//! across a 258 s film. [`audio::loudness`] measures EBU R128 on the same samples
//! and agrees with ffmpeg's `ebur128` — which is the measurement the `loudness`
//! quality gate runs — to **0.041 LU**.
//!
//! Captions are drawn by the same loop as everything else. [`captions`] compiles a
//! caption track into cues and an ASS document; [`captions::rasteriser`] asks
//! FFmpeg for one RGBA overlay per timeline frame over a synthetic transparent
//! source, and `Frames` composites those overlays into the same [`Canvas`], in
//! the working space, on the frame loop's own clock. FFmpeg is asked to *draw
//! text* and nothing else — it never sees a clip, never picks a frame and never
//! writes a picture — so the pull-based model survives, and a film with captions
//! costs one extra bounded subprocess for a window that has any.
//!
//! What this phase does not do is still said loudly rather than degraded quietly
//! — see [`plan::Plan::notes`] and [`ExecError::Unimplemented`].
//!
//! # A transition costs time (SPEC C8)
//!
//! The rule, and the miscount it prevents: a `d`-frame dissolve means the two
//! clips overlap by **exactly** `d` frames, so two 240-frame clips joined by a
//! 24-frame dissolve are **456** frames of output and not 480. It is stated once,
//! in `film_ir` (E025), and [`plan::Plan::compile`] asks the validator for the
//! answer rather than keeping a second copy of the arithmetic — two copies of an
//! overlap rule would be free to disagree at exactly the boundary the constraint
//! is about. The overlap is then stored on both of the join's layers, so a frame's
//! weight is an O(1) lookup and no seam exists for a split to double-count.
//!
//! # Geometry has one order and one pivot ([`geom`])
//!
//! `crop -> scale -> rotate -> pan`, on every frame of every clip, static or
//! animated, with the position in the IR's filter list not entering into it. The
//! old renderer had two orders — a static path that put the canvas fit first and
//! never re-fitted, and an animated path that always re-fitted — so the same
//! document produced two different pictures depending on which path it took. And
//! because a uniform zoom does not change the aspect ratio, the re-fit was the
//! identity on a push-in: it undid the zoom exactly and left resampling blur as
//! the only evidence that anything had happened. [`geom`] keeps the scale factor
//! the curve gave it and lets the crop do the cropping.
//!
//! A `Motion.x` / `Motion.y` pan is now the last line of a mapping rather than a
//! property the chain builder registered and never read. The test that proves it
//! is `a_pan_lands_the_picture_where_it_was_asked_to` in
//! `crates/film-exec/tests/geometry.rs`.

use std::ops::Range;
use std::path::{Path, PathBuf};

use film_ir::Frame;
use serde::{Deserialize, Serialize};

use crate::colour::Rgb;
use crate::ledger::MAX_CLIP_FRAMES;

pub mod audio;
pub mod blend;
pub mod captions;
pub mod colour;
pub mod decode;
pub mod encode;
pub mod geom;
pub mod grade;
pub mod ledger;
pub mod numeric;
pub mod parallel;
pub mod plan;
pub mod preview;
pub mod property;
pub mod render;
pub mod schedule;
pub mod sequence;

pub use audio::{AudioFormat, Bed, GainCurve, Samples};
pub use blend::{BlendMode, Join, JoinKind, Paint};
pub use decode::{DecodeConfig, Decoder};
pub use encode::{EncodeSpec, Encoder};
pub use geom::{Placed, Transform, TransformTrack};
pub use grade::{Grade, Setting};
pub use ledger::{FrameLedger, LayerTiming, SourceTracker};
pub use parallel::Threads;
pub use plan::{Layer, Plan, SourceColour, SpeedSpec, Working};
pub use property::Property;
pub use render::{Frames, Renderer};
pub use schedule::{Active, Schedule, Span};

/// Everything that can go wrong on the way from IR to pixels.
///
/// Every variant names the thing that was wrong and, where a person can act on
/// it, the clip or track it belongs to (SPEC C7: an agent auditing a report
/// should be able to point at a field, not at a stack).
#[derive(Debug, thiserror::Error)]
pub enum ExecError {
    #[error("clip `{clip}` references unknown asset `{asset}`")]
    UnknownAsset { clip: String, asset: String },

    /// Two video tracks claim the same `order`, so the stack is not a stack.
    ///
    /// Its own variant rather than another `InvalidJoin` because the two are
    /// about different things and an operator reading the message should not have
    /// to work out which: one is a transition that cannot be composited, the
    /// other is a document that never said which track is in front. The body is
    /// the validator's own wording, so the plan and `film-lang validate` cannot
    /// describe the same fault differently.
    #[error("the video tracks do not stack:\n  {}", .issues.join("\n  "))]
    SharedTrackOrder { issues: Vec<String> },

    #[error("speed must be a positive finite number, got {speed}")]
    SpeedNotPositive { speed: f64 },

    #[error("speed {speed} is outside the range the ledger can hold exactly")]
    SpeedOutOfRange { speed: f64 },

    #[error("clip `{clip}` has a speed curve with no keys: its rate is undefined")]
    EmptySpeedCurve { clip: String },

    #[error("clip would run {frames} frames, past the ledger's ceiling of {MAX_CLIP_FRAMES}")]
    ClipTooLong { frames: String },

    /// A clip placed so close to the end of `i64` that its last frame is not
    /// representable. The error exists because the alternative is spectacular:
    /// `at + len` wraps negative, the layer schedules itself *before* the window
    /// starts, and the render produces a short file that reports success.
    #[error(
        "clip `{clip}` at frame {at} running {len} frames ends past the largest frame \
         representable ({MAX_CLIP_FRAMES} is also the ledger's clip ceiling)"
    )]
    TimelineOverflow { clip: String, at: i64, len: i64 },

    #[error("exact time arithmetic overflowed while computing {what} at local frame {layer_local}")]
    ArithmeticOverflow {
        what: &'static str,
        layer_local: i64,
    },

    #[error(
        "a layer was asked for local frame {to} after it had already advanced to {from}; \
         frames only advance"
    )]
    BackwardsQuery { from: i64, to: i64 },

    #[error("clip `{clip}`: {source}")]
    Clip {
        clip: String,
        #[source]
        source: Box<ExecError>,
    },

    #[error("`{0}` was not found on PATH")]
    ToolMissing(String),

    #[error("`{tool}` exited with {code}\n{stderr}")]
    ToolFailed {
        tool: String,
        code: i32,
        stderr: String,
    },

    /// The decoder ran out of frames before the clip's last one.
    ///
    /// Its own variant because FFmpeg will not report it: a short `-ss`, an
    /// `image2` sequence with a hole in its numbering, or a stale in-point all
    /// produce a clean exit and a short render. C11 makes frame-sequence
    /// completeness film-lang's job, and this is that job's failure.
    #[error(
        "asset `{asset}` ended after {got} frame(s) but clip `{clip}` needs source frame \
         {wanted}; the source is shorter than the IR says"
    )]
    SourceTooShort {
        asset: String,
        clip: String,
        wanted: Frame,
        got: Frame,
    },

    #[error("no usable video track: every video track is muted or empty")]
    NoVideoTrack,

    // --------------------------------------------------------------- preview
    /// A window with no frames in it.
    ///
    /// Its own variant because it is the one preview mistake that looks like
    /// success: a sheet of zero cells tiles into a valid, blank, completely
    /// uninformative PNG. A range that starts at or after the film ends is
    /// refused by name instead.
    #[error("the range {}..{} has no frames in it: it does not meet the film", .start.0, .end.0)]
    EmptyWindow { start: Frame, end: Frame },

    /// A sheet was asked to label its cells and this machine has no font.
    ///
    /// Separate from [`ExecError::ToolMissing`] because the tool *is* there: it
    /// is the label, the thing that makes a cell citable, that cannot be drawn.
    /// A sheet without labels is still a sheet (`--no-label`), so this names the
    /// way out rather than failing the render.
    #[error(
        "a labelled sheet needs a font and none was found (FILM_LANG_FONT={env}); point \
         FILM_LANG_FONT at a .ttf/.otf, or ask for an unlabelled sheet"
    )]
    NoLabelFont { env: String },

    // ------------------------------------------------------------- captions
    /// The caption rasteriser drew fewer frames than the window needs.
    ///
    /// Its own variant because FFmpeg will not report it: a filter that was
    /// configured but produced no frames, a source that ended early and a cue
    /// whose text draws nothing all exit 0 with a short pipe. The consequence is
    /// the specific failure this project has already hit once — a caption that
    /// silently does not appear is indistinguishable from a caption that was
    /// never in the cut — so the frame that was due is named rather than a black
    /// rectangle being handed to the encoder as the end of the film.
    #[error(
        "the caption rasteriser stopped after timeline frame {produced}, but frame {wanted} \
         was due: libass drew fewer overlays than the window needs"
    )]
    CaptionOverlayShort { produced: Frame, wanted: Frame },

    /// An overlay that is not the canvas's own size.
    ///
    /// A caption composited at a different size than the picture under it does
    /// not match, and cropping it to fit would be the silent version of the same
    /// defect, so the size check is a refusal.
    #[error(
        "a caption overlay is {}x{} and the canvas it is compositing onto is {}x{}: a caption \
         cannot be scaled onto a canvas",
        .overlay.0, .overlay.1, .canvas.0, .canvas.1
    )]
    CaptionOverlaySize {
        overlay: (u32, u32),
        canvas: (u32, u32),
    },

    /// Something this phase does not do, named so the operator is not left to find
    /// it in the output.
    ///
    /// A separate variant because the project's rule is that unimplemented means
    /// error: SPEC lists the old renderer's silent no-ops (`Motion.x` connected but
    /// inert, `Sendcmd` landing frames at irregular offsets) as defects, and a
    /// warning nobody reads is the same defect with better manners.
    #[error("not implemented in this phase: {what} ({phase})\n  {detail}")]
    Unimplemented {
        what: &'static str,
        phase: &'static str,
        detail: String,
    },

    /// The film is not internally consistent about how its clips meet, so the
    /// compositor refuses it.
    ///
    /// The reported codes come from `film_ir::validate` and are not restated
    /// here: the overlap rule behind E025 lives in one place so the validator and
    /// the render loop cannot drift apart. Their text is passed through verbatim,
    /// because an operator who is being refused a film should read the same
    /// sentence whether they asked the validator or the renderer.
    #[error("the film is not consistent about how its clips meet:\n  {}", .issues.join("\n  "))]
    InvalidJoin { issues: Vec<String> },

    /// A clip declares a transition that has nothing to transition from.
    ///
    /// Either it is the first clip on its track, or the clip before it does not
    /// end exactly `frames` frames after this one starts. The second case is E025
    /// and is caught by the validator; this variant is what is left when the film
    /// is compiled without one, and it refuses rather than dissolving a clip into
    /// the black behind it.
    #[error(
        "clip `{clip}` declares a {frames}-frame {kind} at frame {at}, and no clip on its \
         track ends there: a transition needs the clip before it to end exactly {frames} \
         frames after this one starts (E025)"
    )]
    JoinWithoutPartner {
        clip: String,
        kind: &'static str,
        at: i64,
        frames: i64,
    },

    #[error("scale must be a positive rational, got {num}/{den}")]
    BadScale { num: u32, den: u32 },

    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),

    // ------------------------------------------------------------ audio (C16)
    /// Two beds that cannot be summed because they are not the same shape.
    ///
    /// The mix has no resampler, so this is a refusal rather than a conversion.
    /// The IR carries one `AudioTarget` and no per-clip sample rate or channel
    /// count, so there is nothing to resample *from*: every bed is decoded at
    /// the film's own [`crate::audio::AudioFormat`] before it reaches the mix,
    /// and a bed that is not at that format means a caller skipped that step.
    #[error(
        "audio bed `{clip}` is {} but the mix is {}: beds are decoded at the film's format \
         before mixing, and this mix does not resample",
        .got, .want
    )]
    AudioFormatMismatch {
        clip: String,
        want: crate::audio::AudioFormat,
        got: crate::audio::AudioFormat,
    },

    /// A bed reaches past the end of the programme.
    ///
    /// The ledger decides every clip's length, so this cannot happen for a plan
    /// that came through [`plan::Plan::compile`]. It is its own variant anyway,
    /// because the alternative — truncating the bed — produces a mix that is
    /// correct, silent, and out of sync, which is the failure class SPEC §8 is
    /// a list of.
    #[error("audio bed `{clip}` runs to timeline frame {end} but the film is {timeline} frames")]
    AudioBedPastEnd {
        clip: String,
        end: i64,
        timeline: i64,
    },

    /// A gain curve produced a value that is not a number.
    ///
    /// Its own variant because the consequence is the specific failure the
    /// project has already hit once: `0.0 * inf` is NaN, and an encoder handed
    /// NaN refuses the stream with `Input contains (near) NaN`. Refusing here
    /// names the clip and the frame instead of leaving it to a subprocess.
    #[error("audio gain curve evaluated to {gain} at frame {at}, which is not a finite gain")]
    NonFiniteAudioGain { at: Frame, gain: f64 },

    #[error("a linear audio gain must be finite and non-negative, got {gain}")]
    BadAudioGain { gain: f64 },

    #[error("loudness target must be a finite number of LUFS, got {target_lufs}")]
    BadLoudnessTarget { target_lufs: f64 },

    #[error("audio source range {from_secs}..{to_secs:?} is not a forward span of time")]
    BadAudioRange {
        from_secs: f64,
        to_secs: Option<f64>,
    },

    // ------------------------------------------------- frame sequences (C11)    /// A frame sequence the files on disk do not support.
    ///
    /// Its own variant because every one of these is a case where ffmpeg exits 0
    /// and writes a valid, wrong file: a pattern matching nothing renders empty,
    /// and a hole in the numbering renders short. C11 makes frame-sequence
    /// completeness film-lang's job, and this is that job refusing rather than
    /// reporting — see [`crate::sequence`].
    #[error("frame sequence `{asset}` (`{pattern}`): {problem}")]
    SequenceProblem {
        asset: String,
        pattern: String,
        problem: String,
    },

    // ----------------------------------------------------------------- audio
    /// An audio filter on a clip that contributes no audio.
    ///
    /// **Not** `Unimplemented`: `Volume` and `AudioFade` are both implemented,
    /// and on every clip that has audio they become the bed's gain curve. This
    /// is the other case — a video-track clip, where there is no bed for the
    /// filter to act on. It is its own variant because a film that carries one
    /// compiles, renders, and produces a file whose audio ignores what the
    /// document asked for, which is the silent degradation SPEC lists among the
    /// old renderer's defects. Refusing names the clip and the track, so the
    /// fix is a move from one track to the other.
    #[error(
        "clip `{clip}` on track `{track}` carries {filter}, and a `{track}` clip contributes \
         no audio to mix. Put the filter on a clip on an `Audio` track"
    )]
    AudioFilterWithoutAudio {
        clip: String,
        track: String,
        filter: String,
    },
}

impl ExecError {
    /// Name the clip an arithmetic failure belongs to.
    pub fn in_clip(self, clip: &str) -> ExecError {
        match self {
            ExecError::Clip { .. } | ExecError::UnknownAsset { .. } => self,
            other => ExecError::Clip {
                clip: clip.to_string(),
                source: Box::new(other),
            },
        }
    }
}

/// An integer scale for an output view, e.g. `1/4` for a contact sheet.
///
/// A rational rather than an `f64` because the output *size* must be a whole
/// number of pixels decided identically on every machine (SPEC C3). At 1080p,
/// `0.25` in binary floating point is `0.250000000000000`, and a size computed
/// from it and rounded differently would be a different canvas on a different
/// machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scale {
    pub num: u32,
    pub den: u32,
}

impl Scale {
    pub const FULL: Scale = Scale { num: 1, den: 1 };

    pub fn new(num: u32, den: u32) -> Result<Scale, ExecError> {
        if num == 0 || den == 0 {
            return Err(ExecError::BadScale { num, den });
        }
        let divisor = gcd(num as u64, den as u64) as u32;
        Ok(Scale {
            num: num / divisor,
            den: den / divisor,
        })
    }

    /// A view's pixel size, even-ized by the rule the whole project uses.
    pub fn size(&self, canvas: (u32, u32)) -> (u32, u32) {
        let w = (canvas.0 as u64 * self.num as u64 / self.den as u64) as f64;
        let h = (canvas.1 as u64 * self.num as u64 / self.den as u64) as f64;
        // `even_pixel` has a floor of 2, so a scale that would take a view below
        // two pixels lands on two rather than on zero.
        (
            numeric::even_pixel(w).min(canvas.0),
            numeric::even_pixel(h).min(canvas.1),
        )
    }
}

impl Default for Scale {
    fn default() -> Self {
        Scale::FULL
    }
}

impl std::fmt::Display for Scale {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}x", self.num as f64 / self.den as f64)
    }
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// What an output of this render looks like: a size and a working space.
///
/// A view is not a quality setting. It is the other half of the `render` call,
/// and the reason a preview is the *same code* as a delivery rather than a
/// smaller one.
#[derive(Debug, Clone, PartialEq)]
pub struct View {
    pub width: u32,
    pub height: u32,
    pub scale: Scale,
    /// The domain the compositor's arithmetic happens in (SPEC §3). Declared,
    /// not detected: the same IR must render the same pixels on two machines.
    pub working: Working,
}

impl View {
    /// Full-size delivery.
    ///
    /// Takes a bare canvas and therefore has to *choose* a working space, and it
    /// chooses linear. That is SPEC §3's default and it is right for a caller that
    /// has no plan in hand — but it is a decision made here rather than read from
    /// the film, so a plan that declared `gamma_srgb` would be rendered in linear
    /// light with nothing said, and the plan would still report `gamma_srgb` to
    /// anyone reading it. Use [`View::for_plan`] when there is a plan; this
    /// constructor is for the case where there is not one.
    pub fn delivery(canvas: (u32, u32)) -> View {
        View {
            width: canvas.0,
            height: canvas.1,
            scale: Scale::FULL,
            working: Working::Linear,
        }
    }

    /// A full-size view that takes its size **and its working space** from the
    /// plan.
    ///
    /// The two fields are one decision (SPEC §3: the working space is *declared*,
    /// never detected, or the same IR renders differently on two machines), so a
    /// view built from a plan must not be free to restate it. This is the call to
    /// use for a delivery render, and it is the reason `Plan::working` is worth
    /// having at all.
    pub fn for_plan(plan: &Plan) -> View {
        View {
            width: plan.canvas.0,
            height: plan.canvas.1,
            scale: Scale::FULL,
            working: plan.working,
        }
    }

    /// A scaled view of the same canvas. The working space is a separate argument
    /// because a preview of a film is still the same film: `for_plan` plus a
    /// scale is the pair a caller wants.
    pub fn scaled(canvas: (u32, u32), scale: Scale, working: Working) -> View {
        let (width, height) = scale.size(canvas);
        View {
            width,
            height,
            scale,
            working,
        }
    }

    pub fn pixels(&self) -> usize {
        self.width as usize * self.height as usize
    }

    /// A one-line statement of the view, for reports.
    pub fn describe(&self) -> ViewReport {
        ViewReport {
            width: self.width,
            height: self.height,
            scale: format!("{}/{}", self.scale.num, self.scale.den),
            working: self.working.name().to_string(),
        }
    }
}

/// A serialisable statement of a view, for a report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewReport {
    pub width: u32,
    pub height: u32,
    pub scale: String,
    pub working: String,
}

/// One rendered frame of the film, at one size, in one working space.
///
/// The `f32` payload is **working-space RGB**, interleaved, normalised to
/// `0..=1` and deliberately not clamped: an out-of-range value is a real value a
/// later stage may want to see, and clamping here would hide the matrix's own
/// error. [`Canvas::rgb8`] applies the write boundary — `encode` then quantise —
/// for a consumer that wants 8-bit codes.
///
/// `timeline` is the point of the type. A frame produced by a range render is not
/// frame zero of that range, so the timeline frame travels with the pixels; see
/// [`FrameLedger::origin`].
#[derive(Debug, Clone, PartialEq)]
pub struct Canvas {
    pub timeline: Frame,
    pub width: u32,
    pub height: u32,
    pub working: Working,
    pub rgb: Vec<f32>,
}

impl Canvas {
    /// An empty canvas at the start of a film. Black, zero alpha, ready to be
    /// painted into.
    pub fn blank(view: &View, timeline: Frame) -> Canvas {
        Canvas::sized(view.width, view.height, view.working, timeline)
    }

    /// The same, without needing a [`View`].
    pub fn sized(width: u32, height: u32, working: Working, timeline: Frame) -> Canvas {
        Canvas {
            timeline,
            width,
            height,
            working,
            rgb: vec![0.0; width as usize * height as usize * 3],
        }
    }

    pub fn pixels(&self) -> usize {
        self.width as usize * self.height as usize
    }

    /// The working values, exactly as composited.
    pub fn working_values(&self) -> &[f32] {
        &self.rgb
    }

    /// One pixel, in the working space.
    pub fn pixel(&self, x: u32, y: u32) -> Option<Rgb> {
        let i = ((y as usize) * self.width as usize + x as usize).checked_mul(3)?;
        Some(Rgb {
            r: *self.rgb.get(i)?,
            g: *self.rgb.get(i + 1)?,
            b: *self.rgb.get(i + 2)?,
        })
    }

    /// The pixel as a consumer outside the compositor sees it: 8-bit, encoded.
    ///
    /// This is the only place the write boundary is applied for a byte
    /// comparison, and both steps are the pinned ones from `crate::colour`:
    /// `WorkingSpace::encode` then `quantize_code`.
    pub fn rgb8(&self) -> Vec<u8> {
        self.rgb
            .iter()
            .map(|v| crate::colour::quantize_code(self.working.as_colour().encode(*v) * 255.0))
            .collect()
    }

    /// A short digest of the pixels, for a report or a regression note.
    pub fn checksum(&self) -> u64 {
        // FNV-1a over the raw f32 bits, so a change of one bit anywhere in the
        // frame changes it.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for v in &self.rgb {
            for byte in v.to_bits().to_le_bytes() {
                hash ^= byte as u64;
                hash = hash.wrapping_mul(0x100_0000_01b3);
            }
        }
        hash
    }
}

/// Locate an external tool, honouring `FILM_LANG_<NAME>` first.
///
/// The same contract `film_media::exec::tool_path` offers, duplicated rather than
/// called: SPEC §5.1 makes `cli -> {exec, gate, media} -> ir` a one-way
/// dependency graph, and `film-media` is not below `film-exec`. Eleven lines is
/// a cheaper price than an edge that points the wrong way for the rest of the
/// rewrite.
pub fn tool_path(name: &str) -> Result<PathBuf, ExecError> {
    let var = format!("FILM_LANG_{}", name.to_uppercase());
    if let Ok(p) = std::env::var(&var) {
        if !p.trim().is_empty() {
            return Ok(PathBuf::from(p));
        }
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path) {
        for candidate in tool_candidates(name, &dir) {
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    Err(ExecError::ToolMissing(name.to_string()))
}

/// Bare name, then the Windows executable extension: a tool installed by either
/// spelling is the tool.
fn tool_candidates(name: &str, dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if cfg!(windows) {
        out.push(dir.join(format!("{name}.exe")));
    }
    out.push(dir.join(name));
    out
}

/// SPEC C13 under the name the SPEC uses it.
///
/// A thin alias over [`Renderer::frames`], which is the only implementation. It
/// exists so the shape `render(frames: Range<Frame>) -> impl Iterator<Item =
/// Canvas>` is a real function in this crate rather than a description of one,
/// and so a reviewer grepping for the entry point finds exactly one.
pub fn render<'a>(
    renderer: &'a mut Renderer,
    frames: Range<Frame>,
) -> Result<impl Iterator<Item = Result<Canvas, ExecError>> + 'a, ExecError> {
    renderer.frames(frames)
}
