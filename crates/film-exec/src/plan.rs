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

use film_ir::{Curve, Film, Fps, Frame, MediaKind, TrackKind};
use serde::{Deserialize, Serialize};

use crate::ExecError;
use crate::blend::{BlendMode, Join, JoinKind};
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
/// `film_ir::MediaInfo` does not carry `matrix` / `range` / `primaries` /
/// `transfer` yet — SPEC §8 lists that as a defect to fix, and it belongs to
/// the phase that adds them. Until then this is a *declared* belief with a
/// documented default, not a probe result, and the honest consequence is stated
/// on [`SourceColour::default`]. The enum names here carry no coefficients:
/// the matrices themselves stay in `crate::colour`, so there is exactly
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
        refuse_disagreeing_joins(film)?;

        // O(1) asset lookup (SPEC §6). `Film::asset` is a linear scan, and a
        // plan that scanned the asset list once per clip would be O(clips ×
        // assets) — the only quadratic left in the compiler.
        let assets: HashMap<&str, &film_ir::Asset> =
            film.assets.iter().map(|a| (a.id.as_str(), a)).collect();

        let canvas = numeric::canvas(film.meta.width, film.meta.height);
        let mut layers: Vec<Layer> = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        let mut total = Frame(0);
        // `(layer slot, kind, frames)` for every join a clip declares, wired to
        // both of its sides once the layer order is final.
        let mut declared: Vec<(usize, JoinKind, Frame)> = Vec::new();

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
                if clip.is_caption() {
                    return Err(ExecError::Unimplemented {
                        what: "a caption body on a video track",
                        phase: "captions are Phase 6",
                        detail: format!("clip `{}`", clip.id),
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
                // Filters are resolved into `geometry` and `grade` below, and only
                // the ones this phase does not own are refused. The refusal names
                // the filter rather than "a clip filter", because the geometry and
                // grading filters used to be refused by exactly this block — a
                // blanket refusal is what let `Motion.x` sit in a document for a
                // release looking implemented.
                for filter in &clip.filters {
                    if let film_ir::Filter::Volume { .. } | film_ir::Filter::AudioFade { .. } =
                        filter
                    {
                        return Err(ExecError::Unimplemented {
                            what: "an audio filter on a clip",
                            phase: "audio is a later phase",
                            detail: format!("clip `{}` carries {filter:?}", clip.id),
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
                    join_in: None,
                    join_out: None,
                    opacity: 1.0,
                    blend: BlendMode::Normal,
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

fn refuse_disagreeing_joins(film: &Film) -> Result<(), ExecError> {
    let report = film_ir::validate(film);
    let issues: Vec<String> = report
        .errors()
        .filter(|i| JOIN_CODES.contains(&i.code.as_str()))
        .map(|i| format!("{}: {}", i.code, i.message))
        .collect();
    if issues.is_empty() {
        return Ok(());
    }
    Err(ExecError::InvalidJoin { issues })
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
