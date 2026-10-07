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

use film_ir::{Curve, Film, Fps, Frame, MediaKind, TrackKind, Transition};
use film_render::colour::{ChromaSiting, Range as CodeRange, WorkingSpace, YuvMatrix};
use film_render::numeric;
use serde::{Deserialize, Serialize};

use crate::ExecError;
use crate::ledger::{LayerTiming, SPEED_DEN};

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
/// `film_ir::MediaInfo` does not carry `matrix` / `range` / `primaries` /
/// `transfer` yet — SPEC §8 lists that as a defect to fix, and it belongs to
/// the phase that adds them. Until then this is a *declared* belief with a
/// documented default, not a probe result, and the honest consequence is stated
/// on [`SourceColour::default`]. The enum names here carry no coefficients:
/// the matrices themselves stay in `film_render::colour`, so there is exactly
/// one table of them in the project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceColour {
    pub matrix: ColourMatrix,
    pub range: ColourRange,
    pub siting: Siting,
}

/// The luma/chroma basis of a source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColourMatrix {
    /// Kr 0.299, Kb 0.114 — SD.
    Bt601,
    /// Kr 0.2126, Kb 0.0722 — HD and above.
    #[default]
    Bt709,
}

/// The code range a source stores.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColourRange {
    /// Studio swing, luma 16..=235.
    #[default]
    Limited,
    /// Full swing, 0..=255.
    Full,
}

/// Where a source's chroma samples sit on its luma grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Siting {
    /// Centred: a chroma sample covers the pair of luma columns it sits between.
    #[default]
    Mpeg2,
    /// Left-sited (JPEG): a chroma sample sits on the leftmost column it covers.
    Jpeg,
}

impl SourceColour {
    /// The decode boundary's belief when the IR does not say.
    ///
    /// **BT.709, limited range, centred chroma** — the right answer for HD
    /// delivery and the wrong answer for an SD or full-range source, and the
    /// project cannot currently tell those apart because `MediaInfo` does not
    /// carry the attributes. Consequences of guessing wrong, for the record:
    /// a full-range source read as limited loses contrast in the shadows; an
    /// SD source read as BT.709 shifts saturated reds. Neither raises an error,
    /// which is precisely why the value is explicit and serialised rather than
    /// inferred at the decoder — a wrong belief is now visible in `--plan-only`
    /// output instead of invisible in a filter string.
    pub const DEFAULT: SourceColour = SourceColour {
        matrix: ColourMatrix::Bt709,
        range: ColourRange::Limited,
        siting: Siting::Mpeg2,
    };

    pub fn matrix(&self) -> YuvMatrix {
        match self.matrix {
            ColourMatrix::Bt601 => YuvMatrix::Bt601,
            ColourMatrix::Bt709 => YuvMatrix::Bt709,
        }
    }

    pub fn range(&self) -> CodeRange {
        match self.range {
            ColourRange::Limited => CodeRange::Limited,
            ColourRange::Full => CodeRange::Full,
        }
    }

    pub fn siting(&self) -> ChromaSiting {
        match self.siting {
            Siting::Mpeg2 => ChromaSiting::Mpeg2,
            Siting::Jpeg => ChromaSiting::Jpeg,
        }
    }

    /// The ffmpeg spelling of the matrix, for `scale=in_color_matrix`.
    ///
    /// Spelled as ffmpeg names them rather than as this crate names them:
    /// `smpte170m` is what ffmpeg calls BT.601, and asking for `bt601` works
    /// only on some builds and fails on others, which is not a distinction
    /// worth carrying.
    pub fn matrix_name(&self) -> &'static str {
        match self.matrix {
            ColourMatrix::Bt601 => "smpte170m",
            ColourMatrix::Bt709 => "bt709",
        }
    }

    /// `tv` is studio swing, `pc` is full swing. Neither is a word.
    pub fn range_name(&self) -> &'static str {
        match self.range {
            ColourRange::Limited => "tv",
            ColourRange::Full => "pc",
        }
    }
}

impl Default for SourceColour {
    fn default() -> Self {
        SourceColour::DEFAULT
    }
}

/// The domain the compositor's arithmetic happens in.
///
/// The same two choices as `film_render::colour::WorkingSpace`, named here so the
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
    pub dest: Rect,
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
    /// Things this phase does not do, in words, so a caller can print them
    /// rather than discover them as a missing audio stream in the output file.
    pub notes: Vec<String>,
}

impl Plan {
    /// Compile a film. Pure: no I/O, no clock, no subprocess.
    pub fn compile(film: &Film) -> Result<Plan, ExecError> {
        Self::compile_with(film, SourceColour::DEFAULT, Working::Linear)
    }

    /// Compile a film with the working space and source colour spelled out.
    ///
    /// Both parameters exist because `film_ir::Film` does not carry them yet
    /// (SPEC §8 lists both as defects to fix). Threading them through here
    /// means adding the IR fields later is a change of one call site rather
    /// than a change of every consumer.
    pub fn compile_with(
        film: &Film,
        colour: SourceColour,
        working: Working,
    ) -> Result<Plan, ExecError> {
        // O(1) asset lookup (SPEC §6). `Film::asset` is a linear scan, and a
        // plan that scanned the asset list once per clip would be O(clips ×
        // assets) — the only quadratic left in the compiler.
        let assets: HashMap<&str, &film_ir::Asset> =
            film.assets.iter().map(|a| (a.id.as_str(), a)).collect();

        let canvas = numeric::canvas(film.meta.width, film.meta.height);
        let mut layers: Vec<Layer> = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        let mut total = Frame(0);

        for (track_index, track) in film.tracks.iter().enumerate() {
            if track.muted {
                continue;
            }
            match track.kind {
                TrackKind::Video => {}
                TrackKind::Caption => {
                    return Err(ExecError::Unimplemented {
                        what: "a caption track with clips",
                        phase: "captions are Phase 6",
                        detail: format!(
                            "track `{}` carries {} caption clip(s); a caption track is not \
                             dropped silently",
                            track.id,
                            track.clips.len()
                        ),
                    });
                }
                TrackKind::Audio => {
                    if !track.clips.is_empty() {
                        notes.push(format!(
                            "audio track `{}` ({} clip(s)) is not mixed in this phase; \
                             Phase 5 owns audio and the output file carries no audio stream",
                            track.id,
                            track.clips.len()
                        ));
                    }
                    continue;
                }
            }

            for clip in &track.clips {
                if clip.is_caption() {
                    return Err(ExecError::Unimplemented {
                        what: "a caption body on a video track",
                        phase: "captions are Phase 6",
                        detail: format!("clip `{}`", clip.id),
                    });
                }
                if let Some(t) = &clip.transition_in {
                    if *t != Transition::Cut {
                        return Err(ExecError::Unimplemented {
                            what: "a non-cut transition",
                            phase: "transitions are Phase 3",
                            detail: format!(
                                "clip `{}` joins with {:?}; this phase renders hard cuts and \
                                 will not quietly degrade a dissolve to one",
                                clip.id, t
                            ),
                        });
                    }
                }
                if let Some(filter) = clip.filters.first() {
                    return Err(ExecError::Unimplemented {
                        what: "a clip filter",
                        phase: "affine, animation and grading are Phase 4",
                        detail: format!(
                            "clip `{}` carries {} filter(s), first is {:?}",
                            clip.id,
                            clip.filters.len(),
                            filter
                        ),
                    });
                }

                let asset =
                    assets
                        .get(clip.asset.as_str())
                        .ok_or_else(|| ExecError::UnknownAsset {
                            clip: clip.id.clone(),
                            asset: clip.asset.clone(),
                        })?;
                if asset.media.kind == MediaKind::FrameSequence {
                    return Err(ExecError::Unimplemented {
                        what: "a frame-sequence asset",
                        phase: "sequences are not wired in this phase",
                        detail: format!(
                            "asset `{}`: the image2 demuxer stops at the first missing index and \
                             exits 0, so a sequence needs the completeness check before it can \
                             be decoded here",
                            asset.id
                        ),
                    });
                }

                let speed = SpeedSpec::from_clip(clip)?;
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
                    z: track_index as u32,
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
                    dest: Rect {
                        x: 0,
                        y: 0,
                        w: canvas.0,
                        h: canvas.1,
                    },
                });
            }
        }

        layers.sort_by_key(|l| (l.z, l.index));
        for (i, layer) in layers.iter_mut().enumerate() {
            layer.index = i;
        }

        notes.push(
            "composited in linear light: no clip blends, dissolves or fades in this phase, so \
             every active layer paints opaquely in z-order"
                .to_string(),
        );

        Ok(Plan {
            name: film.meta.name.clone(),
            film_fps: film.meta.fps,
            canvas,
            working,
            total,
            layers,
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
}
