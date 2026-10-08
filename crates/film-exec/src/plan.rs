//! Compiling a [`Film`] into a render plan: a pure, serialisable data structure.
//!
//! Everything a frame will ever need is decided here, once, from the IR alone.
//! That has three consequences the rest of the crate depends on:
//!
//! * **Purity.** No I/O, no ffmpeg, no clock, no filesystem. A plan can be
//!   built for a film whose assets do not exist, which is what makes
//!   `--plan-only` a dry run that never lies about whether a file is readable.
//! * **One resolution of every ambiguity.** Track order becomes a `z` here,
//!   speed becomes an exact rational here, and the source's colour attributes
//!   become the decode boundary's declared belief here. Nothing downstream
//!   re-decides any of them.
//! * **Serialisability.** The plan is the thing an agent audits when it asks
//!   what a render *will* do, so it round-trips through JSON unchanged.
//!
//! The z-order deserves a note. SPEC §4 says a track has an explicit `order`
//! and that z-order comes from it. `film_ir::Track` has no `order` field yet,
//! so this phase resolves z from the track's position in `Film::tracks`, which
//! is the same thing as an `order` of `0, 1, 2, ...` and is equally explicit:
//! declared order, stable across runs, serialised into the plan. When
//! `Track::order` lands, [`Plan::compile`] is the single line that changes, and
//! because the resolved `z` is *in* the plan, nothing downstream can disagree
//! with it.

use std::collections::HashMap;

use film_ir::{AudioTarget, Curve, Film, Fps, Frame, KeyValue, MediaKind, Track, TrackKind};
use serde::{Deserialize, Serialize};

use crate::ExecError;
use crate::blend::{BlendMode, Join, JoinKind};
use crate::captions::{self, Captions};
use crate::colour::{ChromaSiting, Range as CodeRange, WorkingSpace, YuvMatrix};
use crate::geom::TransformTrack;
use crate::grade::Grade;
use crate::ledger::{LayerTiming, SPEED_DEN};
use crate::numeric;

/// Where a clip's picture lands on the canvas, in canvas pixels.
///
/// Phase 2 composites every clip full-canvas, because a transform is Phase 4
/// work. The rectangle is still resolved here rather than assumed by the
/// compositor, so the geometry a plan reports is the geometry that will be
/// drawn, and adding a transform later cannot quietly change what a plan says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

/// The colour attributes the compositor *believes* a source has.
///
/// **This is the field that keeps SPEC C15 honest.** Chroma subsampling must
/// never enter the compositor, and the only place subsampled chroma is ever
/// touched is the decoder's upconversion. That upconversion is not reversible
/// information — once 4:2:0 has been thrown away, nothing in the pixel data says
/// which matrix or which range produced it. So the decode boundary has to state
/// all three, and the compositor has to trust the statement.
///
/// The type itself now lives in `film_ir`, because a statement about a source
/// belongs to the document rather than to the compositor: while it lived here,
/// the only way to reach it was a parameter of [`Plan::compile_with`], so every
/// asset in a film was read as one belief and a mixed-source document could not
/// be expressed at all. What stays here is the *conversion* into
/// [`crate::colour`], which is this crate's arithmetic and cannot live one layer
/// down.
pub use film_ir::{ColourMatrix, ColourRange, Siting, SourceColour};

/// The luma/chroma basis, as the arithmetic names it.
pub fn yuv_matrix(matrix: ColourMatrix) -> YuvMatrix {
    match matrix {
        ColourMatrix::Bt601 => YuvMatrix::Bt601,
        ColourMatrix::Bt709 => YuvMatrix::Bt709,
        ColourMatrix::Smpte240 => YuvMatrix::Bt240,
    }
}

/// The code range, as the arithmetic names it.
pub fn code_range(range: ColourRange) -> CodeRange {
    match range {
        ColourRange::Limited => CodeRange::Limited,
        ColourRange::Full => CodeRange::Full,
    }
}

/// Where the chroma samples sit, as the arithmetic names it.
pub fn chroma_siting(siting: Siting) -> ChromaSiting {
    match siting {
        Siting::Mpeg2 => ChromaSiting::Mpeg2,
        Siting::Jpeg => ChromaSiting::Jpeg,
    }
}

/// The ffmpeg spelling of the matrix, for `scale=in_color_matrix`.
///
/// Spelled as ffmpeg names them rather than as this project names them:
/// `smpte170m` is what ffmpeg calls BT.601, and asking for `bt601` works
/// only on some builds and fails on others, which is not a distinction
/// worth carrying.
///
/// BT.240 has no spelling ffmpeg accepts for `in_color_matrix` — the filter
/// takes `auto`, `bt709`, `fcc`, `bt601`, `smpte170m`, `smpte240m` and
/// `bt2020ncl`, and rejects the bare name — so this asks for `fcc`. **The
/// plan report prints the declared name** rather than this one, so a
/// substitution cannot hide behind an argument.
pub fn matrix_name(matrix: ColourMatrix) -> &'static str {
    match matrix {
        ColourMatrix::Bt601 => "smpte170m",
        ColourMatrix::Bt709 => "bt709",
        ColourMatrix::Smpte240 => "fcc",
    }
}

/// `tv` is studio swing, `pc` is full swing. Neither is a word.
pub fn range_name(range: ColourRange) -> &'static str {
    match range {
        ColourRange::Limited => "tv",
        ColourRange::Full => "pc",
    }
}

/// A source's colour in the words the IR spells it in.
///
/// The **declared** names, not the ffmpeg ones, so a reader auditing
/// `--plan-only` sees `bt709` where the document said `bt709` and can tell when
/// the decoder was handed something else. `matrix_name` is where a substitution
/// would hide; this is where it has to be visible.
pub fn describe_colour(colour: &SourceColour) -> String {
    let matrix = match colour.matrix {
        ColourMatrix::Bt601 => "bt601",
        ColourMatrix::Bt709 => "bt709",
        ColourMatrix::Smpte240 => "smpte240",
    };
    let range = match colour.range {
        ColourRange::Limited => "limited",
        ColourRange::Full => "full",
    };
    let siting = match colour.siting {
        Siting::Mpeg2 => "mpeg2",
        Siting::Jpeg => "jpeg",
    };
    format!("{matrix} / {range} / {siting}")
}

/// The domain the compositor's arithmetic happens in.
///
/// The same two choices as `crate::colour::WorkingSpace`, named here so the
/// plan round-trips through JSON with the spelling SPEC §3 uses in the IR
/// (`linear` / `gamma_srgb`). The colour module keeps the arithmetic and this type
/// keeps the vocabulary; [`Working::as_colour`] is the one conversion between
/// them, so a new working space cannot be spelled two ways.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Working {
    /// Linear light. The default, and the only one that makes averaging correct.
    #[default]
    Linear,
    /// Gamma-encoded sRGB values, blended as stored. Darkens every dissolve
    /// relative to its endpoints; SPEC §3 keeps it because someone wants it, and
    /// names it as a structural defect rather than a feature.
    GammaSrgb,
}

impl Working {
    /// The colour module's spelling of this choice.
    pub fn as_colour(self) -> WorkingSpace {
        match self {
            Working::Linear => WorkingSpace::Linear,
            Working::GammaSrgb => WorkingSpace::GammaSrgb,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Working::Linear => "linear",
            Working::GammaSrgb => "gamma_srgb",
        }
    }
}

/// How fast a clip runs, as an exact rational.
///
/// A speed is a rate: it multiplies frame counts, and a `f64` speed multiplied
/// by a frame count and rounded is where the old renderer lost frames. So the
/// speed is quantised *once*, here, to [`SPEED_DEN`], and every later question
/// about it is answered on integers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SpeedSpec {
    /// A constant rate, `num / SPEED_DEN`.
    Constant { num: i64 },
    /// A rate that varies over the clip. Evaluated through a cursor, because a
    /// curve scanned per frame is `O(frames × keys)` (SPEC §6).
    Curve(Curve),
}

impl SpeedSpec {
    pub fn constant(speed: f64) -> Result<Self, ExecError> {
        if !(speed.is_finite() && speed > 0.0) {
            return Err(ExecError::SpeedNotPositive { speed });
        }
        let num = (speed * SPEED_DEN as f64).round();
        if !(num >= 1.0 && num <= i64::MAX as f64) {
            return Err(ExecError::SpeedOutOfRange { speed });
        }
        Ok(SpeedSpec::Constant { num: num as i64 })
    }

    /// The clip's rate, as the ledger wants it.
    ///
    /// A curve whose keys all carry the same value *is* a constant rate, however
    /// it was spelled, and it is resolved to one here: a cursor and an interval
    /// walk for a rate that never moves is work bought for nothing. The rule is
    /// the values, not the key count or the interpolation mode — a stepped curve
    /// holding one value for its whole length is a constant rate too.
    pub fn from_clip(clip: &film_ir::Clip) -> Result<Self, ExecError> {
        match &clip.speed_curve {
            None => Self::constant(clip.speed),
            Some(speed) => match speed.curve.keys.first() {
                None => Err(ExecError::EmptySpeedCurve {
                    clip: clip.id.clone(),
                }),
                Some(first) => {
                    let constant = speed
                        .curve
                        .keys
                        .iter()
                        .all(|k| k.value.to_bits() == first.value.to_bits());
                    if constant {
                        Self::constant(first.value)
                    } else {
                        Ok(SpeedSpec::Curve(speed.curve.clone()))
                    }
                }
            },
        }
    }
}

/// One resolved picture layer: everything the compositor needs, already decided.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Layer {
    /// Index into [`Plan::layers`]. This is the identity the scheduler, the
    /// decoder pool and the frame ledger all use, so there is exactly one way
    /// to ask "which picture is this".
    pub index: usize,
    pub clip_id: String,
    pub track_id: String,
    /// Compositing order, ascending: `0` is painted first and every later layer
    /// paints over it. Resolved from track order at compile time.
    pub z: u32,
    pub asset_id: String,
    /// The asset path **exactly as the IR spells it**, so the plan stays a pure
    /// function of the IR and stays portable between machines. The project root
    /// is joined on at the decode boundary, where I/O is allowed to happen.
    pub asset_path: String,
    pub asset_fps: Fps,
    pub asset_kind: MediaKind,
    /// The asset's own pixel dimensions, as the IR declares them. Used only to
    /// choose a resampling kernel — a downscale needs a different one from an
    /// upscale — and never to decide a colour.
    pub source_size: (u32, u32),
    /// Timeline placement: the clip is alive on `[at, at + len)`.
    pub at: Frame,
    pub len: Frame,
    pub src_in: Frame,
    pub src_out: Frame,
    pub speed: SpeedSpec,
    pub colour: SourceColour,
    /// Whether [`Layer::colour`] was **stated** or **defaulted**.
    ///
    /// A decode has to believe something, so a source that declares nothing is
    /// read as [`SourceColour::DEFAULT`] rather than refused — refusing would
    /// make every document that predates the field unrenderable, and the field
    /// is new. But the belief is kept apart from the statement, because a caller
    /// that publishes `--plan-only` has to be able to say which is which, and a
    /// full-range source read as limited loses shadow contrast silently.
    ///
    /// "Stated" covers both the document and an explicit
    /// [`Plan::compile_with`] override: the question is **who chose this
    /// colour**, not whether it came from JSON. An override is a caller naming a
    /// colour on purpose, which is the opposite of a guess.
    pub colour_is_declared: bool,
    pub dest: Rect,
    /// The join this clip *introduces*, resolved at compile time.
    ///
    /// Its interval is this clip's first `frames` frames, because a transition
    /// consumes the overlap and E025 requires the overlap to be exactly the
    /// transition. `None` is a hard cut, and a cut is the absence of a join rather
    /// than a join of zero frames — a zero-frame join would be a second spelling
    /// of the same thing and the two would have to be kept in agreement.
    pub join_in: Option<Join>,
    /// The join this clip's *last* `frames` frames are consumed by: the join the
    /// next clip on this track introduces.
    ///
    /// Stored on both sides rather than looked up, so each layer answers "how much
    /// of me, here" in O(1) and neither side needs the other's index. The two
    /// copies name the same interval by construction — which is [`Plan::joins`]'s
    /// check — and the plan refuses rather than rendering if they ever do not.
    pub join_out: Option<Join>,
    /// The layer's own opacity, `0..=1`. Multiplied into whatever weight a join
    /// puts on it, so a clip can be held at partial opacity independently of how
    /// it joins.
    pub opacity: f32,
    /// The layer's own blend mode, used whenever no join is in play.
    pub blend: BlendMode,
    /// Every animated geometry property of this clip, on the clip-local clock.
    ///
    /// Resolved here rather than at the frame, so a plan is a complete statement
    /// of what a render will do: an agent auditing `--plan-only` sees the curves,
    /// the interpolation and the timebase without starting a render. It is a
    /// **track** and not a transform, because a transform is a per-frame value
    /// and a plan is a per-film one — and because the track's interval cursor is
    /// the thing that makes a 2400-key shot cost no more per frame than a still.
    ///
    /// A clip with no geometry filter gets [`TransformTrack::identity`], which is
    /// a value and not an `Option`: there is no branch downstream asking whether a
    /// clip has geometry, only a transform that happens to be the identity.
    pub geometry: TransformTrack,
    /// Every graded parameter of this clip, on the clip-local clock. Same
    /// argument, and the same superset relation: a constant is a one-key curve.
    pub grade: Grade,
}

impl Layer {
    /// The first timeline frame after this clip's last.
    pub fn end(&self) -> Frame {
        Frame(self.at.0 + self.len.0)
    }

    /// Is this layer's picture on screen at `frame`?
    pub fn alive_at(&self, frame: Frame) -> bool {
        frame.0 >= self.at.0 && frame.0 < self.end().0
    }

    /// The timing arithmetic for this layer, in exact integers.
    ///
    /// The same function the compiler called, so a ledger built later cannot
    /// disagree with the length the plan published.
    pub fn timing(&self, film_fps: Fps) -> Result<LayerTiming, ExecError> {
        LayerTiming::new(
            self.at,
            self.src_in,
            self.src_out,
            self.asset_fps,
            film_fps,
            self.speed.clone(),
        )
    }
}

/// One clip's audio, resolved: everything the mix needs, decided here.
///
/// **A bed, not a layer.** A [`Layer`] is a picture: it has a rectangle, a blend
/// mode and a place in the z-order. A bed has none of those — it is a span of
/// timeline and a gain curve, and it is summed with every other bed rather than
/// painted over one. Keeping them separate types is what stops the two from
/// being conflated later, which would be the filtergraph mistake in a new coat.
///
/// The gain is a [`Curve`] in **decibels** rather than a `gain_db: f64`, and that
/// is the whole reason a `Volume` and an `AudioFade` can both be expressed. The
/// old renderer had `volume=gain_db` and `afade=t=out:st=..:d=..` as two filters
/// with no way to say both at once, so a clip could be faded *or* attenuated but
/// not faded-and-attenuated, and there was no curve in either. A fade here is
/// just a pair of extra keys, and `GainCurve` — which holds decibels and converts
/// on read — interpolates the ramp in the domain where a fade is linear.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioBed {
    /// The clip this bed came from. SPEC C7: an agent auditing a refusal should be
    /// able to point at a clip.
    pub clip_id: String,
    pub track_id: String,
    /// Timeline placement, identical to the layer's: `[at, at + len)`.
    pub at: Frame,
    /// From the ledger, the same function the picture layer used, so the two
    /// cannot disagree about how long a clip runs.
    pub len: Frame,
    pub src_in: Frame,
    pub src_out: Frame,
    pub asset_id: String,
    /// Exactly as the IR spells it, for the same reason a layer's is: a plan
    /// stays portable and `--plan-only` never depends on a working directory.
    pub asset_path: String,
    pub asset_fps: Fps,
    /// Quantised once, here, by the same rule the picture layers use.
    pub speed: SpeedSpec,
    /// This bed's gain over the programme, in decibels. Always at least one key.
    pub gain_db: Curve,
}

impl AudioBed {
    /// The first timeline frame after this bed's last.
    pub fn end(&self) -> Frame {
        Frame(self.at.0 + self.len.0)
    }

    /// The clip-local frame a timeline frame lands on, for a gain lookup.
    pub fn local_of(&self, timeline: Frame) -> Frame {
        Frame(timeline.0 - self.at.0)
    }

    /// The timing arithmetic, from the same constructor the picture layer uses.
    pub fn timing(&self, film_fps: Fps) -> Result<LayerTiming, ExecError> {
        LayerTiming::new(
            self.at,
            self.src_in,
            self.src_out,
            self.asset_fps,
            film_fps,
            self.speed.clone(),
        )
    }
}

/// The gain curve a clip's audio filters describe, in decibels.
///
/// **`Volume` and `AudioFade` are one curve, not two filters.** A clip that asks
/// for a constant `-6 dB` *and* a one-second fade-in gets a curve that starts at
/// `-inf` and settles at `-6`, not a `volume` filter the fade then multiplies
/// into something else. The order matters: the fade is expressed *in decibels on
/// top of* the constant, so a fade's endpoints are exact.
///
/// Fades are clamped to the clip's own length. An `afade` longer than the clip
/// was a real ffmpeg behaviour — the fade simply never completed — and clamping
/// reproduces it without handing ffmpeg a filter, and without a curve whose last
/// key is past the end of the programme.
fn gain_db_from_filters(filters: &[film_ir::Filter], len: Frame, film_fps: Fps) -> Curve {
    let mut constant = 0.0f64;
    let mut fade_in: Option<f64> = None;
    let mut fade_out: Option<f64> = None;
    for filter in filters {
        match filter {
            film_ir::Filter::Volume { gain_db } => constant += *gain_db,
            film_ir::Filter::AudioFade { in_secs, out_secs } => {
                if let Some(s) = in_secs {
                    fade_in = Some(fade_in.map_or(*s, |a: f64| a.max(*s)));
                }
                if let Some(s) = out_secs {
                    fade_out = Some(fade_out.map_or(*s, |a: f64| a.max(*s)));
                }
            }
            _ => {}
        }
    }

    // A fade's endpoints are silence and full level, so in decibels they are
    // `-inf` and `0`. `-inf` is not representable as a usable key -- it becomes
    // NaN through `10^(x/20)` on the way back out, and `0.0 * NaN` is the NaN
    // the encoder refuses a stream with. So the floor is a silence that is
    // actually silent: -200 dB is 1e-10, which quantises to zero in 16-bit and
    // is 200 dB below the programme.
    const SILENCE_DB: f64 = -200.0;
    let mut keys: Vec<KeyValue> = Vec::new();
    let out_frames = fade_frames(fade_out, len, film_fps);
    let in_frames = fade_frames(fade_in, len, film_fps);
    if in_frames.0 > 0 {
        keys.push(KeyValue {
            at: Frame(0),
            value: SILENCE_DB,
        });
        keys.push(KeyValue {
            at: Frame(in_frames.0),
            value: constant,
        });
    }
    if out_frames.0 > 0 {
        keys.push(KeyValue {
            at: Frame((len.0 - out_frames.0).max(0)),
            value: constant,
        });
        keys.push(KeyValue {
            at: Frame(len.0),
            value: SILENCE_DB,
        });
    }
    if keys.is_empty() {
        keys.push(KeyValue {
            at: Frame(0),
            value: constant,
        });
    }
    // E028's own rule: ordered by `at`, no duplicates. A fade-in and a fade-out
    // that meet exactly on one frame is a legitimate ask — the clip is silent
    // throughout — so the tie is broken on value and the duplicate dropped,
    // rather than refusing a curve the IR can express.
    keys.sort_by(|a, b| a.at.0.cmp(&b.at.0).then(a.value.total_cmp(&b.value)));
    keys.dedup_by(|a, b| a.at == b.at);
    Curve {
        timebase: film_ir::Timebase::SourceFrame,
        interp: film_ir::Interp::Linear,
        keys,
    }
}

/// A fade's duration in seconds, as whole timeline frames, clamped to `len`.
///
/// Seconds because that is the unit `Filter::AudioFade` speaks, frames because
/// that is the unit everything downstream counts in (SPEC C1). `film_fps` is a
/// required argument and not something this derives: a frame count alone does
/// not say what a second is, and a fade silently collapsed to zero frames is a
/// fade that does not exist.
fn fade_frames(secs: Option<f64>, len: Frame, film_fps: Fps) -> Frame {
    let Some(s) = secs else {
        return Frame(0);
    };
    if !(s.is_finite() && s > 0.0) {
        return Frame(0);
    }
    // `s * num / den` frames, taken through microseconds so the product stays an
    // integer. A microsecond is 1/2000 of a frame at 24 fps, so the rounding
    // this introduces is not a number any fade can express.
    const PER_SECOND: i128 = 1_000_000;
    let micros = (s * PER_SECOND as f64).round() as i128;
    let frames = micros * film_fps.num as i128 / (PER_SECOND * film_fps.den as i128).max(1);
    Frame(i64::try_from(frames).unwrap_or(i64::MAX).clamp(0, len.0))
}

/// A compiled film: resolved layers in z-order, with the timeline's own numbers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub name: String,
    pub film_fps: Fps,
    /// The full-size output canvas, even-ized once (`numeric::canvas`).
    pub canvas: (u32, u32),
    /// The working space the compositor's arithmetic happens in. SPEC §3 declares
    /// this in the IR; `film_ir::Film` has no `colour` block yet, so it comes
    /// from the caller and defaults to linear light, which is SPEC §3's default.
    pub working: Working,
    /// The furthest point any layer reaches. A range render clamps to this.
    pub total: Frame,
    /// Ascending `z`.
    pub layers: Vec<Layer>,
    /// Every clip on an unmuted audio track, resolved into a bed. Empty for a
    /// silent film, and **not** a note saying so: the mix is the authority on
    /// what a film's audio is, and an empty vector here is the statement.
    pub beds: Vec<AudioBed>,
    /// The loudness the film is delivered at, carried so a mixdown can hit it
    /// before the codec rather than after.
    pub audio: AudioTarget,
    /// Every caption track's cues, in track order. Empty for a film with no
    /// captions, and **not** a note saying so: a cue list is the statement, and
    /// `--plan-only` serialises it for an agent to audit before anything is
    /// drawn.
    pub captions: Vec<Captions>,
    /// Things this phase does not do, in words, so a caller can print them
    /// rather than discover them as a missing audio stream in the output file.
    pub notes: Vec<String>,
}

impl Plan {
    /// Compile a film, reading each source's colour from the document.
    ///
    /// This is the path a caller should use. [`Plan::compile_with`] remains for
    /// a caller that wants to override what the document says — a preview, or a
    /// test — and it is no longer the only way to reach a colour, because a
    /// document now carries one per asset.
    pub fn compile(film: &Film) -> Result<Plan, ExecError> {
        Self::compile_with(film, None, Working::Linear)
    }

    /// Compile a film with the working space spelled out, and optionally a
    /// source colour that **overrides** the document.
    ///
    /// `None` is the normal case and reads each asset's own declaration; the
    /// override exists because a preview at a different working space may
    /// legitimately want to see a source as something else, and because a test
    /// needs to state a colour without building a whole document to say it.
    ///
    /// The `working` half is still a parameter rather than a field: the working
    /// space is a property of the *render*, not of the material, and SPEC §3
    /// keeps it on the output rather than on every source.
    pub fn compile_with(
        film: &Film,
        override_colour: Option<SourceColour>,
        working: Working,
    ) -> Result<Plan, ExecError> {
        refuse_unrenderable(film)?;

        // O(1) asset lookup (SPEC §6). `Film::asset` is a linear scan, and a
        // plan that scanned the asset list once per clip would be O(clips ×
        // assets) — the only quadratic left in the compiler.
        let assets: HashMap<&str, &film_ir::Asset> =
            film.assets.iter().map(|a| (a.id.as_str(), a)).collect();

        let canvas = numeric::canvas(film.meta.width, film.meta.height);
        let mut layers: Vec<Layer> = Vec::new();
        let mut beds: Vec<AudioBed> = Vec::new();
        let mut cues: Vec<Captions> = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        // Every asset whose colour nobody declared, named once. The fallback to
        // `SourceColour::DEFAULT` is unavoidable — a decode has to believe
        // something — but a belief that appears once per clip is noise and a
        // belief that appears nowhere is invisible. This is the middle: an asset
        // is listed, by id, with the colour it is being read as.
        //
        // `O(assets)`, not `O(clips × assets)`: an asset used by forty clips is
        // still one line.
        for asset in &film.assets {
            if asset.media.colour.is_none() {
                notes.push(format!(
                    "asset `{}` declares no colour; read as {}",
                    asset.id,
                    describe_colour(&SourceColour::DEFAULT),
                ));
            }
        }
        let mut total = Frame(0);
        // `(layer slot, kind, frames)` for every join a clip declares, wired to
        // both of its sides once the layer order is final.
        let mut declared: Vec<(usize, JoinKind, Frame)> = Vec::new();

        for track in &film.tracks {
            if track.muted {
                continue;
            }
            match track.kind {
                TrackKind::Video => {}
                TrackKind::Caption => {
                    let on_track = captions::cues(track, film.meta.fps)?;
                    if !on_track.is_empty() {
                        cues.push(Captions {
                            track_id: track.id.clone(),
                            cues: on_track,
                        });
                    }
                    continue;
                }
                TrackKind::Audio => {
                    let mut ordered: Vec<&film_ir::Clip> = track.clips.iter().collect();
                    ordered.sort_by_key(|c| c.at.0);
                    for clip in ordered {
                        if let Some(bed) = audio_bed(clip, &assets, track, film.meta.fps)? {
                            total = total.max(bed.end());
                            beds.push(bed);
                        }
                    }
                    continue;
                }
            }

            // The document's own stacking key, not this loop's index.
            //
            // It used to be `track_index`, which meant a track's place in the
            // file decided what painted over what: reordering two tracks in the
            // JSON changed the picture. `order` says it instead, and the
            // `STACK_CODES` refusal above is what makes the difference visible -
            // two video tracks both at 0 is a document that does not say which
            // is in front, and neither the file order nor a silent tie-break is
            // an answer an author could have meant.
            let z = track.order as u32;

            // Placement order, not document order. Within a track the later clip
            // paints over the earlier one, and the schedule's live set is ordered
            // by `(z, layer)`, so a layer list built in document order would put a
            // track whose clips are not written in order backwards. This is the
            // same order the validator pairs clips in (`sort_by_key(at)`), so the
            // two agree about which clip joins which without either of them
            // restating the other's rule.
            let mut ordered: Vec<&film_ir::Clip> = track.clips.iter().collect();
            ordered.sort_by_key(|c| c.at.0);

            for clip in ordered {
                // A caption body is either on a caption track, where it becomes
                // a cue, or on a video track, where it is nothing. E010 refuses
                // the second case in `film_ir::validate`; this is what is left
                // when a film reaches the compositor without being validated, and
                // it refuses rather than painting a caption as a picture.
                if clip.is_caption() {
                    return Err(ExecError::Unimplemented {
                        what: "a caption body on a video track",
                        phase: "captions belong on a caption track",
                        detail: format!(
                            "clip `{}` sits on video track `{}` and carries a caption body; \
                             a caption is text over the picture, and E010 refuses one that \
                             is not on a `Caption` track",
                            clip.id, track.id
                        ),
                    });
                }
                // A transition the compositor does not implement is an error here
                // as well as at the validator (E019): the plan is a value that
                // round-trips through JSON, so a plan that could *hold* a wipe
                // would be a second way in for the one thing SPEC C8's silent-
                // failure class is about. `wipe` and `dip_to_color` stay refused.
                let join = match &clip.transition_in {
                    None => None,
                    Some(t) => match (JoinKind::resolve(t)?, t.frames()) {
                        // A zero-frame join is a cut, and E020 refuses one declared
                        // as anything else; storing it would divide by
                        // `frames - 1` for a frame that does not exist.
                        (Some(kind), frames) if frames.0 > 0 => Some((kind, frames)),
                        _ => None,
                    },
                };
                // Audio filters are implemented — on the clips that have audio.
                // This block is a *video* track, so there is no bed for them to
                // apply to, and a filter with nothing to act on is a document
                // error rather than an unimplemented one. Saying so stops the
                // other half of the old defect: a `Volume` that compiles, renders
                // and is then silently absent from the output.
                for filter in &clip.filters {
                    if matches!(
                        filter,
                        film_ir::Filter::Volume { .. } | film_ir::Filter::AudioFade { .. }
                    ) {
                        return Err(ExecError::AudioFilterWithoutAudio {
                            clip: clip.id.clone(),
                            track: track.id.clone(),
                            filter: format!("{filter:?}"),
                        });
                    }
                }
                let geometry = TransformTrack::from_clip(clip);
                let grade = Grade::from_clip(clip);

                let asset =
                    assets
                        .get(clip.asset.as_str())
                        .ok_or_else(|| ExecError::UnknownAsset {
                            clip: clip.id.clone(),
                            asset: clip.asset.clone(),
                        })?;
                if asset.media.kind == MediaKind::FrameSequence {
                    // A sequence is a layer like any other. What made this a
                    // refusal was not that a sequence is hard to composite — it
                    // is not — but that the image2 demuxer truncates at the first
                    // hole and exits 0. That is now checked before the first
                    // subprocess opens, in `crate::sequence::resolve`, and it
                    // names the frame. The plan itself stays pure: it does no
                    // I/O and does not need to know whether the files are there.
                    notes.push(format!(
                        "asset `{}` is a frame sequence; its numbering is verified \
                         against the files on disk before any frame is decoded",
                        asset.id
                    ));
                }

                let speed = SpeedSpec::from_clip(clip)?;
                // What this asset's pixels are, as the document says. Declared
                // per asset rather than per film, which is the whole reason the
                // type moved into the IR: a document mixing an SD source with an
                // HD one is ordinary, and a single `compile_with` parameter
                // could not express it.
                let colour =
                    override_colour.unwrap_or(asset.media.colour.unwrap_or(SourceColour::DEFAULT));
                let colour_is_declared = override_colour.is_some() || asset.media.colour.is_some();
                let timing = LayerTiming::new(
                    clip.at,
                    clip.src_in,
                    clip.src_out,
                    asset.media.fps,
                    film.meta.fps,
                    speed.clone(),
                )
                .map_err(|e| e.in_clip(&clip.id))?;
                let len = timing.len();
                let end = clip
                    .at
                    .checked_add(len)
                    .ok_or_else(|| ExecError::TimelineOverflow {
                        clip: clip.id.clone(),
                        at: clip.at.0,
                        len: len.0,
                    })?;
                total = total.max(end);

                layers.push(Layer {
                    index: layers.len(),
                    clip_id: clip.id.clone(),
                    track_id: track.id.clone(),
                    z,
                    asset_id: asset.id.clone(),
                    asset_path: asset.path.clone(),
                    asset_fps: asset.media.fps,
                    asset_kind: asset.media.kind,
                    source_size: (
                        asset.media.width.unwrap_or(canvas.0),
                        asset.media.height.unwrap_or(canvas.1),
                    ),
                    at: clip.at,
                    len,
                    src_in: clip.src_in,
                    src_out: clip.src_out,
                    speed,
                    colour,
                    colour_is_declared,
                    dest: Rect {
                        x: 0,
                        y: 0,
                        w: canvas.0,
                        h: canvas.1,
                    },
                    join_in: None,
                    join_out: None,
                    // The clip's own compositing, as the document stated it. The
                    // `as f32` is the one narrowing in this file and it is safe
                    // for the same reason E035 bounds the value: the validator
                    // refuses anything outside `0..=1`, and an f64 opacity that
                    // round-trips through f32 as a different number would be a
                    // second answer to "how much of this layer".
                    opacity: clip.opacity as f32,
                    blend: clip.blend,
                    geometry,
                    grade,
                });
                if let Some((kind, frames)) = join {
                    declared.push((layers.len() - 1, kind, frames));
                }
            }
        }

        layers.sort_by_key(|l| (l.z, l.index));
        for (i, layer) in layers.iter_mut().enumerate() {
            layer.index = i;
        }

        for (incoming_index, kind, frames) in declared {
            wire_join(&mut layers, incoming_index, kind, frames)?;
        }

        notes.push(format!(
            "composited in {}: {} join(s), each of which consumes its declared overlap once \
             and is never stacked",
            working.name(),
            layers.iter().filter(|l| l.join_in.is_some()).count()
        ));
        if !beds.is_empty() {
            notes.push(format!(
                "{} audio bed(s) mixed in the f64 sample domain and summed, never averaged, \
                 to a target of {} LUFS",
                beds.len(),
                film.audio.integrated_lufs
            ));
        }
        if !cues.is_empty() {
            notes.push(format!(
                "{} caption track(s), {} cue(s) total, drawn by \
                 `captions::rasteriser` over the whole window; the document that \
                 becomes pixels is `captions::document`, and is what `--plan-only` \
                 publishes",
                cues.len(),
                cues.iter().map(|c| c.cues.len()).sum::<usize>()
            ));
        }

        Ok(Plan {
            name: film.meta.name.clone(),
            film_fps: film.meta.fps,
            canvas,
            working,
            total,
            layers,
            beds,
            audio: film.audio.clone(),
            captions: cues,
            notes,
        })
    }

    /// The number of frames a full delivery render produces.
    pub fn total_frames(&self) -> Frame {
        self.total
    }

    /// The delivery view: full size, full range.
    pub fn delivery_range(&self) -> std::ops::Range<Frame> {
        Frame(0)..self.total
    }

    /// One layer, by clip id.
    pub fn layer(&self, clip_id: &str) -> Option<&Layer> {
        self.layers.iter().find(|l| l.clip_id == clip_id)
    }

    /// Every join in the film, in timeline order.
    ///
    /// The same [`Join`] twice, from both of its sides, deduplicated: a join is
    /// one interval of the output and it has to be readable as one thing. A report
    /// that listed the two copies separately would invite the reader to add them.
    pub fn joins(&self) -> Vec<Join> {
        let mut joins: Vec<Join> = Vec::new();
        for layer in &self.layers {
            for join in [layer.join_in, layer.join_out].into_iter().flatten() {
                if !joins.contains(&join) {
                    joins.push(join);
                }
            }
        }
        joins.sort_by_key(|j| (j.at, j.frames));
        joins
    }

    /// The frames a transition removed from the timeline: the overlap, counted
    /// once per join.
    ///
    /// **SPEC C8.** `sum(clip lengths) - total == consumed`, and it is the
    /// statement that a transition costs time rather than stacking. A plan whose
    /// sum of lengths equalled its total would be a plan where dissolves occupy no
    /// time at all, which is the miscount the whole module exists to make
    /// impossible.
    pub fn consumed_by_joins(&self) -> Frame {
        let sum: i64 = self.layers.iter().map(|l| l.len.0).sum();
        Frame((sum - self.total.0).max(0))
    }
}

/// Resolve one clip on an audio track into a bed.
///
/// `None` for a clip with nothing to contribute, which is a real case rather than
/// an error: a caption track is not an audio track, and a clip whose asset
/// declares no audio still has to occupy its slot on the timeline — which it
/// does, as a silent bed, because the picture is what defines the film's length.
///
/// The length comes from the ledger, through the same constructor the picture
/// layers use. A second copy of "how long is this clip" is a second opinion
/// about the one number everything else depends on.
fn audio_bed(
    clip: &film_ir::Clip,
    assets: &HashMap<&str, &film_ir::Asset>,
    track: &Track,
    film_fps: Fps,
) -> Result<Option<AudioBed>, ExecError> {
    if clip.is_caption() {
        return Ok(None);
    }
    let asset = assets
        .get(clip.asset.as_str())
        .ok_or_else(|| ExecError::UnknownAsset {
            clip: clip.id.clone(),
            asset: clip.asset.clone(),
        })?;
    let speed = SpeedSpec::from_clip(clip)?;
    let timing = LayerTiming::new(
        clip.at,
        clip.src_in,
        clip.src_out,
        asset.media.fps,
        film_fps,
        speed.clone(),
    )
    .map_err(|e| e.in_clip(&clip.id))?;
    let len = timing.len();
    Ok(Some(AudioBed {
        clip_id: clip.id.clone(),
        track_id: track.id.clone(),
        at: clip.at,
        len,
        src_in: clip.src_in,
        src_out: clip.src_out,
        asset_id: asset.id.clone(),
        asset_path: asset.path.clone(),
        asset_fps: asset.media.fps,
        speed,
        gain_db: gain_db_from_filters(&clip.filters, len, film_fps),
    }))
}

/// The validator codes the compositor refuses on.
///
/// SPEC C8's rule — a `d`-frame transition means the clips overlap by exactly `d`
/// frames — is stated once, in `film_ir`, and this crate asks for the answer
/// instead of restating the rule. A second copy of `overlap == frames` inside
/// film-exec would be a second opinion about the same number, free to disagree at
/// exactly the boundary the constraint is about.
///
/// **Two codes, and the choice of two is the point.** The compositor is not the
/// validator, and a code earns a place here only if *rendering anyway would mean
/// rendering a different film than the one that was written*:
///
/// * **E025** — the declared transition and the declared placement disagree, so
///   the blend region would be the wrong size. This is C8 itself.
/// * **E019** — a transition this compositor does not implement, which would
///   otherwise be drawn as a cut. Also enforced by [`JoinKind::resolve`]; the
///   duplication is deliberate, because a plan round-trips through JSON and a
///   value that can be spelled in a plan is a value that can reach the
///   compositor.
///
/// The other three are left where they are, and it is worth saying why, because
/// "the validator catches it" is only a good answer if the compositor really does
/// agree with the validator on all of them:
///
/// * **E020**, a zero-length transition. The compositor reads a zero-frame join
///   as no join at all — a hard cut — which is the same answer the validator's
///   own rule gives it. Agreement, not a second opinion.
/// * **E023**, an overlap with no transition. Two layers painting opaquely over
///   each other has one well-defined answer: the later clip covers the earlier,
///   which is exactly what the same placements produce with a hard cut, and the
///   film's length is unchanged. The render is deterministic and matches the
///   placement that was written; whether the *author* meant a transition is a
///   question about the document, which is the validator's.
/// * **E021**, a transition longer than the shorter adjacent clip. The blend
///   simply runs out of incoming clip before it runs out of frames, and the
///   remaining frames show the outgoing one. Odd rather than wrong, and again a
///   statement about the document.
///
/// A film that trips one of those three is refused by `film-lang validate` before
/// it reaches a render, which is where the operator is told.
const JOIN_CODES: [&str; 2] = ["E019", "E025"];

/// A z-order two video tracks both claim, which leaves the stack undefined.
const STACK_CODES: [&str; 1] = ["E034"];

/// Refuse the documents the compositor cannot honour, in the order the plan
/// needs them.
///
/// Both codes are statements about the *document* rather than about the compiled
/// layers, and `film_ir` is the only place that can make them: re-deriving
/// either here would be a second answer to the same question, and the two would
/// eventually disagree. So this asks the validator and reads its codes.
///
/// One pass for both. `film_ir::validate` walks the whole document, and asking it
/// once per rule would make the plan's cost a function of how many rules the
/// plan happens to enforce - the wrong direction for SPEC §6.
fn refuse_unrenderable(film: &Film) -> Result<(), ExecError> {
    let report = film_ir::validate(film);
    let mut issues: Vec<String> = Vec::new();
    for code in JOIN_CODES {
        issues.extend(
            report
                .errors()
                .filter(|i| i.code == code)
                .map(|i| format!("{}: {}", i.code, i.message)),
        );
    }
    if !issues.is_empty() {
        return Err(ExecError::InvalidJoin { issues });
    }
    let issues: Vec<String> = report
        .errors()
        .filter(|i| STACK_CODES.contains(&i.code.as_str()))
        .map(|i| format!("{}: {}", i.code, i.message))
        .collect();
    if !issues.is_empty() {
        return Err(ExecError::SharedTrackOrder { issues });
    }
    Ok(())
}

/// Point a declared join at both of its sides.
///
/// The incoming side is known — it is the clip that declared it. The outgoing side
/// is found *geometrically*: the layer on the same track that ends exactly where
/// the join ends. That is not a second statement of the overlap rule, it is the
/// consequence of it, and finding the partner by shape rather than by position
/// means the two sides cannot be paired wrongly and then rendered. A join with no
/// partner is a film whose transition has nothing to transition from, and the
/// compositor refuses it rather than dissolving one clip into the black behind it.
fn wire_join(
    layers: &mut [Layer],
    incoming_index: usize,
    kind: JoinKind,
    frames: Frame,
) -> Result<(), ExecError> {
    let join = Join::new(kind, layers[incoming_index].at, frames);
    let end = join.end().ok_or(ExecError::ArithmeticOverflow {
        what: "join end",
        layer_local: join.at.0,
    })?;
    let track = layers[incoming_index].track_id.clone();
    let partner = layers
        .iter()
        .enumerate()
        .filter(|(i, l)| *i != incoming_index && l.track_id == track && l.at <= join.at)
        .filter(|(_, l)| l.end() == end)
        .max_by_key(|(_, l)| l.at)
        .map(|(i, _)| i);

    let Some(outgoing_index) = partner else {
        return Err(ExecError::JoinWithoutPartner {
            clip: layers[incoming_index].clip_id.clone(),
            kind: kind.name(),
            at: join.at.0,
            frames: frames.0,
        });
    };
    layers[incoming_index].join_in = Some(join);
    layers[outgoing_index].join_out = Some(join);
    Ok(())
}
