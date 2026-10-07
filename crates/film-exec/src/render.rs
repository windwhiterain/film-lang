//! The pull loop: the only code path from IR to pixels.
//!
//! One iterator, one composite per step, no lookahead. [`Renderer::frames`] opens
//! a decoder when a layer becomes alive, closes it when the layer dies, and holds
//! nothing else — which is what makes peak memory a function of how many layers
//! are on screen *right now* and of nothing else. A 2400-keyframe animated shot
//! occupies the same memory as a still, because a keyframe is a number in a plan
//! and not a buffer.
//!
//! # Delivery, preview and triptych are the same call
//!
//! | output | call |
//! |---|---|
//! | delivery | `frames(0..total)` on a full-size [`View`] |
//! | contact sheet | `frames(a..b)` on a quarter-size view |
//! | cut triptych | `frames(a-1..b+1)` on a half-size view |
//!
//! There is no "preview mode" variable anywhere in this crate, and that is the
//! mechanism rather than a promise: a preview cannot diverge from delivery
//! because there is no second implementation to diverge into.
//!
//! # Where a frame's identity lives
//!
//! Every produced [`Canvas`] carries the timeline frame it is. Nothing here
//! assumes a range starts at zero; see [`crate::ledger::FrameLedger`].

use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};

use film_ir::Frame;

use crate::blend::{self, Paint};
use crate::captions;
use crate::captions::rasteriser::{Rasteriser, Window as CaptionWindow};
use crate::decode::{DecodeConfig, Decoder, RawFrame};
use crate::encode::{EncodeSpec, Encoder};
use crate::geom::{self, Placed, Transform, TransformTrack};
use crate::grade::{Grade, Setting};
use crate::ledger::{FrameLedger, SourceTracker};
use crate::parallel::Threads;
use crate::plan::{Plan, SourceColour};
use crate::schedule::Active;
use crate::{Canvas, ExecError, View, Working};

/// A compiled film, plus everything the pull loop needs to run it.
///
/// Owns no decoded frames and no plans for future frames: [`Renderer::frames`]
/// resolves one frame at a time from the plan, and the only state that survives a
/// step is a decoder for each *currently live* layer and the cursor into the
/// schedule.
#[derive(Debug)]
pub struct Renderer {
    plan: Plan,
    root: PathBuf,
    view: View,
    decode: DecodeConfig,
    /// How many workers composite one frame's pixels. See [`crate::parallel`].
    threads: Threads,
    schedule: crate::schedule::Schedule,
    /// How many subprocesses this renderer has opened over its lifetime. One per
    /// layer activation, so a preview that starts mid-film opens only the decoders
    /// the frames it asks for need.
    decoders_opened: u64,
}

impl Renderer {
    /// Prepare a render. Opens nothing: the first subprocess starts when the first
    /// frame needs a source.
    pub fn new(plan: Plan, root: &Path, view: View, decode: DecodeConfig) -> Renderer {
        let schedule = crate::schedule::Schedule::new(&plan);
        Renderer {
            plan,
            root: root.to_path_buf(),
            view,
            decode,
            threads: Threads::default(),
            schedule,
            decoders_opened: 0,
        }
    }

    /// Composite this film's frames on `threads` workers.
    ///
    /// The default is whatever this machine can run at once, and
    /// [`Threads::one`] is the sequential path: the same arithmetic, the same
    /// pixels, no thread. **The pixels do not depend on this.** A frame is split
    /// by row band, a row is computed from that row alone, and so a frame drawn
    /// on twenty workers and a frame drawn on one are the same frame — which is a
    /// claim with a test behind it rather than a promise, because the alternative
    /// would be a render whose output depended on the core count.
    pub fn with_threads(mut self, threads: Threads) -> Renderer {
        self.threads = threads;
        self
    }

    /// The worker count this renderer composites with.
    pub fn threads(&self) -> Threads {
        self.threads
    }

    pub fn plan(&self) -> &Plan {
        &self.plan
    }

    pub fn view(&self) -> &View {
        &self.view
    }

    pub fn schedule(&self) -> &crate::schedule::Schedule {
        &self.schedule
    }

    /// How many decoder subprocesses this renderer has opened over its lifetime.
    ///
    /// The cost of a preview, stated rather than assumed: a storyboard samples a
    /// window, and the number of spawns is the number of contiguous runs its
    /// samples formed.
    pub fn decoders_opened(&self) -> u64 {
        self.decoders_opened
    }

    /// The same plan at a different size. A contact sheet is this, not a
    /// different renderer.
    pub fn at_view(&self, view: View) -> Renderer {
        Renderer {
            plan: self.plan.clone(),
            root: self.root.clone(),
            view,
            decode: self.decode.clone(),
            threads: self.threads,
            schedule: self.schedule.clone(),
            decoders_opened: 0,
        }
    }

    /// Another renderer over the same film, sharing nothing with this one.
    ///
    /// The pull loop keeps its decoders inside the iterator it hands out, so two
    /// renderers are two independent sets of subprocesses — which is what lets
    /// a preview pull several windows of one film **at once** without sharing
    /// any state and without a second code path. See [`crate::preview`].
    pub fn fork(&self) -> Renderer {
        Renderer {
            plan: self.plan.clone(),
            root: self.root.clone(),
            view: self.view.clone(),
            decode: self.decode.clone(),
            threads: self.threads,
            schedule: self.schedule.clone(),
            decoders_opened: 0,
        }
    }

    /// **The entry point (SPEC C13).**
    ///
    /// Pull one frame at a time over `range`. The iterator owns the decoders for
    /// the layers alive in the window, so dropping it mid-range kills the
    /// subprocesses rather than leaving them decoding a film nobody is watching.
    pub fn frames(&mut self, range: Range<Frame>) -> Result<Frames<'_>, ExecError> {
        // Sequence verification happens here, once per window, **before** the
        // first frame. It is the only place it can be cheap: a decoder is opened
        // lazily, so a hole in a sequence that the window never reaches would
        // otherwise never be looked for, and a window that does reach it would
        // discover it half way through a render and leave a partial file behind.
        // The check is deliberately at window level rather than per layer for
        // the same reason the range is a window at all: one preflight, then a
        // pull loop with no I/O decisions left in it.
        let sequences = crate::sequence::resolve(&self.plan, &self.root)?;
        let ledger = FrameLedger::new(&self.plan, range)?;
        let placed = Placed::new((self.view.width, self.view.height));
        // Opened here, before the first frame, for the same reason the sequence
        // check is: a window whose captions cannot be drawn must be refused while
        // there is still nothing on disk to leave behind, not half way through.
        let captions = self.open_captions(&ledger)?;
        Ok(Frames {
            renderer: self,
            ledger,
            active: Active::new(),
            decoders: HashMap::new(),
            trackers: HashMap::new(),
            scratch: Vec::new(),
            placed,
            geometry: HashMap::new(),
            grades: HashMap::new(),
            sequences,
            captions,
            index: 0,
            done: false,
        })
    }

    /// The caption rasteriser this window needs, or `None`.
    ///
    /// **A question about the window, not about the film.** A film with captions
    /// but a window that lands before the first cue gets no subprocess at all,
    /// which is what keeps the cost proportional to the captions actually on
    /// screen rather than to the film's cue list. A film with no captions gets
    /// none either, and that is the whole of what "captions are optional" means
    /// here.
    ///
    /// The cues are rebased onto the window before the rasteriser sees them, so
    /// the rasteriser is never told where the window started — see
    /// [`captions::window_cues`].
    fn open_captions(&self, ledger: &FrameLedger) -> Result<Option<Rasteriser>, ExecError> {
        let window = ledger.range();
        let cues = captions::window_cues(&self.plan.captions, window.clone());
        if cues.is_empty() {
            return Ok(None);
        }
        Ok(Some(Rasteriser::open(
            CaptionWindow {
                fps: self.plan.film_fps,
                width: self.view.width,
                height: self.view.height,
                origin: window.start,
                count: Frame(window.end.0.saturating_sub(window.start.0)),
            },
            &cues,
            &self.root,
        )?))
    }

    /// The window a call to [`Renderer::frames`] would produce, without producing
    /// any of it. This is where a caller reads `frame_origin`.
    pub fn window(&self, range: Range<Frame>) -> Result<crate::ledger::WindowReport, ExecError> {
        Ok(FrameLedger::new(&self.plan, range)?.describe())
    }
}

/// The pull iterator. Yields one [`Canvas`] per frame in the window.
#[derive(Debug)]
pub struct Frames<'a> {
    renderer: &'a mut Renderer,
    ledger: FrameLedger,
    /// The schedule cursor, advanced once per frame and never rewound.
    active: Active,
    /// Layer index -> a live subprocess. Bounded by the live layer count.
    decoders: HashMap<usize, Decoder>,
    /// Layer index -> where its source pointer is. Bounded by the live layer count.
    trackers: HashMap<usize, SourceTracker>,
    /// One layer's working-space RGB, reused every frame.
    scratch: Vec<f32>,
    /// One layer's resampled picture, reused every frame. Bounded by the live
    /// layer count, like everything else here: a second layer allocates a second
    /// `Placed`, and a dead one releases it.
    placed: Placed,
    /// Per live layer, the interval cursors into its geometry curves. A cursor and
    /// not a value, because a clip's curves are asked for once per frame and a
    /// curve scanned per frame is `O(frames * keys)` (SPEC §6). Bounded by the
    /// live layer count and released with the layer.
    geometry: HashMap<usize, TransformTrack>,
    /// Per live layer, the same for its grade.
    grades: HashMap<usize, Grade>,
    /// Frame-sequence assets resolved from the files, one per distinct sequence
    /// asset. Empty for a film with no sequences, which is the common case and
    /// costs one allocation at window level.
    sequences: HashMap<String, crate::sequence::SequenceInput>,
    /// One caption rasteriser for the whole window, or `None` when no cue lands
    /// on it. Pulled one overlay per frame, in the same lockstep as the decoders
    /// and for the same reason: the whole overlay stream is never in memory at
    /// once.
    captions: Option<Rasteriser>,
    index: u64,
    done: bool,
}

impl Iterator for Frames<'_> {
    type Item = Result<Canvas, ExecError>;

    fn next(&mut self) -> Option<Result<Canvas, ExecError>> {
        if self.done || self.index >= self.ledger.count() {
            self.done = true;
            return None;
        }
        let timeline = self.ledger.timeline_at(self.index);
        match self.compose(timeline) {
            Ok(canvas) => {
                self.index += 1;
                Some(Ok(canvas))
            }
            Err(e) => {
                // Stop at the first failure rather than yielding a black frame
                // after it: a caller that ignores errors should end up with a short
                // iterator, never with plausible-looking pictures after a real error.
                self.done = true;
                Some(Err(e))
            }
        }
    }
}

impl Frames<'_> {
    /// How many frames this window will produce.
    pub fn count(&self) -> u64 {
        self.ledger.count()
    }

    /// The window's `frame_origin`.
    pub fn origin(&self) -> Frame {
        self.ledger.origin()
    }

    fn compose(&mut self, timeline: Frame) -> Result<Canvas, ExecError> {
        // Copy what the composite needs out of the renderer, so the borrow of
        // `renderer` ends here and `decoders` / `trackers` stay free to mutate.
        let (width, height, working) = (
            self.renderer.view.width,
            self.renderer.view.height,
            self.renderer.view.working,
        );
        let mut canvas = Canvas::sized(width, height, working, timeline);

        let alive = self.active.advance_to(&self.renderer.schedule, timeline);
        let alive = alive.to_vec();
        self.retire(&alive);

        for layer_index in alive {
            let timing = self
                .ledger
                .timing(layer_index)
                .ok_or(ExecError::NoVideoTrack)?;
            let local = Frame(timeline.0 - timing.at().0);
            let tracker = self.trackers.entry(layer_index).or_default();
            let source = tracker.advance(timing, local)?;

            let layer = &self.renderer.plan.layers[layer_index];
            // How much of this layer, here. Outside a join it is the layer's own
            // opacity, which is the hard cut; inside one it is the join's decision,
            // taken from the join stored on the layer, so the two sides of a
            // transition cannot be read as two different opinions about it.
            let paint = blend::paint_at(layer, timeline);
            if paint.is_nothing() {
                // A side of a fade that is not shown. Decoding it would cost a
                // subprocess's worth of work for a picture no frame can see, and
                // the source tracker has already advanced past it, which is the
                // only state that had to survive.
                continue;
            }
            let decoder = match self.decoders.entry(layer_index) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => {
                    let decoder = Decoder::open(
                        layer,
                        &self.renderer.root,
                        source,
                        width,
                        height,
                        &self.renderer.decode,
                        &layer.clip_id,
                        self.sequences.get(&layer.asset_id),
                    )?;
                    self.renderer.decoders_opened += 1;
                    e.insert(decoder)
                }
            };
            let frame = decoder.frame_at(source)?;

            // Geometry, then grading, then compositing. The order is stated once
            // and in [`crate::geom`] and [`crate::grade`]; what belongs here is only
            // the arithmetic of it. Resampling first means a non-linear grade sees
            // an average of light rather than an average of an already-graded
            // signal, and the two orders differ exactly where a picture is being
            // resampled, which is where a grade is easiest to get wrong quietly.
            let transform = self
                .geometry
                .entry(layer_index)
                .or_insert_with(|| layer.geometry.clone())
                .at(local, (width, height), self.renderer.view.scale);
            let setting = self
                .grades
                .entry(layer_index)
                .or_insert_with(|| layer.grade.clone())
                .at(local);

            // Everything this layer does to a pixel, from the decoded picture to
            // the canvas, in one call. It is a call and not a method because
            // `frame` still borrows the decoder out of `self.decoders` while the
            // three buffers it writes are fields of `self` — and because one
            // function that owns the whole per-pixel chain is the thing that keeps
            // a worker's arithmetic and the single-threaded arithmetic the same
            // code rather than two implementations of one description.
            Self::composite_layer(
                self.renderer.threads,
                frame,
                layer.colour,
                working,
                &transform,
                &setting,
                paint,
                (width, height),
                &mut self.scratch,
                &mut self.placed,
                &mut canvas.rgb,
            );
        }
        // Captions last, and always: a caption is over the picture under every
        // z, so compositing one before a layer would let that layer paint over
        // the text it was written on top of. The overlay arrives by timeline
        // frame, not by position in a stream, so this is the frame loop's clock
        // and not a second schedule.
        if let Some(raster) = self.captions.as_mut() {
            raster
                .overlay_at(timeline)?
                .composite_onto(&mut canvas, working)?;
        }
        Ok(canvas)
    }

    /// One layer's whole contribution to one frame, on `threads` workers.
    ///
    /// **Two phases, two scopes, and the join between them is the end of the
    /// first.** Phase one reads the decoded picture and writes the transposed
    /// planes; phase two reads those planes and writes the canvas. The order is
    /// forced — a canvas row's samples land anywhere in the picture, so no band
    /// may sample before every band has finished transposing — and it is forced
    /// by scope rather than by a barrier, because the two phases need the same
    /// `Placed` borrowed two different ways: the first mutably, into the planes,
    /// the second mutably into the surface while reading those planes. Those two
    /// sets of bands cannot coexist, and the end of a scope is exactly the point
    /// at which the first set is dropped. It is also the point at which no worker
    /// is running, which is the same property a failed frame needs.
    ///
    /// With `threads` at one, or with a canvas too short to be worth a thread,
    /// both phases are one band and both scopes are this thread: the same
    /// arithmetic, the same pixels, and no thread created.
    ///
    /// **What is not here.** No worker holds a frame. Every band is a slice of
    /// the caller's own buffers, so the worker count costs no memory, and no two
    /// bands write the same byte, so it costs no determinism either.
    ///
    /// Compositing is `blend`'s arithmetic, called over a whole covered band and
    /// over a covered run where the band has a hole, so a rotation's vacated
    /// corner is left showing the layer beneath under *every* blend mode rather
    /// than being flattened to the layer's own value first — which for a multiply
    /// or a screen would be a visible darkening or lightening of a pixel this
    /// layer never touched.
    #[allow(clippy::too_many_arguments)]
    fn composite_layer(
        threads: Threads,
        frame: &RawFrame,
        colour: SourceColour,
        working: Working,
        transform: &Transform,
        setting: &Setting,
        paint: Paint,
        picture: (u32, u32),
        scratch: &mut Vec<f32>,
        placed: &mut Placed,
        canvas: &mut [f32],
    ) {
        let (width, height) = picture;
        let Some(draw) = transform.resolve(picture, placed.view()) else {
            // A crop window holding nothing of the picture. The sequential path
            // reached the same place through `drawn.covered == 0`, before it
            // graded or composited anything.
            return;
        };

        // ---------------------------------------------------------------
        // Phase one: the read boundary, and the transpose into the planes.
        //
        // Both walk the picture's own rows, contiguously, and each writes only
        // its own band of its own two buffers. The plane sizing is here and not
        // inside a band because a resize is not a per-row decision.
        // ---------------------------------------------------------------
        scratch.clear();
        scratch.resize((width as usize) * (height as usize) * 3, 0.0);
        placed.prepare_planes(picture);

        let picture_rows = threads.rows(picture.1);
        // Three floats a pixel, because the scratch is interleaved and the
        // planes are not: a row of one is `width * 3` and a row of the other is
        // `width`. The two splits differ by exactly that factor and by nothing
        // else.
        let read = crate::parallel::split_rows(&mut *scratch, &picture_rows, picture.0 * 3);
        let planes = placed.plane_bands(&picture_rows, picture.0);
        let phase_one = read
            .into_iter()
            .zip(planes)
            .zip(picture_rows)
            .collect::<Vec<_>>();
        crate::parallel::map_bands(phase_one, |((mut scratch, planes), rows)| {
            // The picture is read by every band and written by none, so a band
            // takes the rows it was given rather than being handed a slice of
            // them: the read side has nothing that needs to be exclusive.
            let first = rows.start as usize * width as usize;
            let pixels = rows.len() as usize * width as usize;
            crate::decode::to_working_planes(
                &frame.y[first..first + pixels],
                &frame.u[first..first + pixels],
                &frame.v[first..first + pixels],
                colour,
                working,
                &mut scratch,
                pixels,
            );
            geom::transpose_rows(&scratch, planes, pixels);
        });

        // ---------------------------------------------------------------
        // Phase two: the resample, the grade, and the composite.
        // ---------------------------------------------------------------
        let canvas_rows = threads.rows(height);
        let surfaces = placed.surface_bands(&canvas_rows);
        let target = crate::parallel::split_rows(canvas, &canvas_rows, width * 3);
        let phase_two = surfaces
            .into_iter()
            .zip(canvas_rows)
            .zip(target)
            .collect::<Vec<_>>();
        crate::parallel::map_bands(phase_two, |((mut surface, rows), canvas)| {
            let covered = draw.rows(&mut surface, &rows);
            if covered == 0 {
                // A band this layer does not reach is graded nowhere and
                // composited nowhere, which is where the sequential path
                // stopped on `drawn.covered == 0`.
                return;
            }
            setting.apply_covered(&mut *surface.rgb, &surface.covered);
            if surface.fully_covered() {
                blend::paint_into(&mut *canvas, &*surface.rgb, working, paint);
            } else {
                for run in surface.runs(rows) {
                    let start = run.offset(width);
                    let end = start + run.floats();
                    blend::paint_into(
                        &mut canvas[start..end],
                        &surface.rgb[start..end],
                        working,
                        paint,
                    );
                }
            }
        });
    }

    /// Close the decoders of layers that have left the screen.
    ///
    /// The memory bound, in one place: a layer that dies releases its subprocess,
    /// its bounded queue and its held frame before the next frame is composed. This
    /// is why peak memory does not move with film length.
    fn retire(&mut self, alive: &[usize]) {
        let dead: Vec<usize> = self
            .decoders
            .keys()
            .copied()
            .filter(|layer| !alive.contains(layer))
            .collect();
        for layer in dead {
            if let Some(decoder) = self.decoders.remove(&layer) {
                // Best effort. A decoder that has already ended is not a render
                // failure — the frames it contributed were already composited — and
                // a decode that failed hard will have surfaced through `next`.
                let _ = decoder.finish();
            }
            self.trackers.remove(&layer);
            self.geometry.remove(&layer);
            self.grades.remove(&layer);
        }
    }
}

impl Drop for Frames<'_> {
    /// A window that ran to its end closes its rasteriser; a window the caller
    /// abandoned does not, and killing it is the right answer rather than reading
    /// overlays for frames nobody asked for.
    fn drop(&mut self) {
        if let Some(raster) = self.captions.take() {
            if self.done {
                // Best effort, for the reason `retire` gives: the frames this
                // rasteriser contributed were already composited, and a non-zero
                // exit after the last overlay is not a render failure. A real
                // failure has already surfaced through `next`.
                let _ = raster.finish();
            }
        }
    }
}

/// What a completed file render reports.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RenderReport {
    /// The window that was rendered, origin included.
    pub window: crate::ledger::WindowReport,
    pub view: crate::ViewReport,
    /// Frames written to the file.
    pub frames: u64,
    /// Layers whose decoders were opened over the whole render.
    pub decoders_opened: u64,
    pub bytes: u64,
    /// What the audio came out as, or `None` for a film with no beds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<AudioReport>,
}

/// What one mixdown produced, for a report.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AudioReport {
    /// The timeline frame this mixdown starts at.
    ///
    /// The same number as `window.origin`, repeated because a consumer of the
    /// audio has to be able to read it **from the audio**: counting frames into
    /// a mixdown is exactly how the old gates reported every finding at a
    /// plausible-looking and entirely wrong timecode.
    pub origin: i64,
    /// Samples in the mix: `samples_for_frames` of the window length, always.
    pub samples: usize,
    /// How many beds contributed at least one sample.
    pub beds: usize,
    /// Largest absolute sample in the sum, before the codec.
    pub peak: f64,
    /// Integrated loudness in LUFS after normalisation, or `None` for silence.
    pub integrated_lufs: Option<f64>,
}

/// Render a window to a file, with audio.
///
/// **Not a second render path.** It is [`Renderer::frames`] with an encoder
/// attached at the end of the loop, so the pixels of a delivery and of a preview
/// come from the same composite by construction. The only thing a file adds is a
/// sink.
///
/// The mixdown is built **first**, over the same window, and handed to the
/// encoder as an already-finished input. That ordering is C16: every audio
/// decision is made on samples in `crate::audio` before a codec touches
/// anything. It is also what carries the window's origin into the audio — a bed
/// is placed relative to `frame_origin`, so a range render's mixdown is the
/// audio of `[a, b)` and not of the whole film with its first `a` frames cut
/// off the front.
pub fn render_to_file(
    plan: &Plan,
    root: &Path,
    view: View,
    range: Range<Frame>,
    out: &Path,
    spec: &EncodeSpec,
    decode: DecodeConfig,
) -> Result<RenderReport, ExecError> {
    let mut renderer = Renderer::new(plan.clone(), root, view.clone(), decode);
    let window = renderer.window(range.clone())?;
    // The mixdown is resolved from the ledger, not from `range`: the ledger is
    // what clamps the window to the film, and mixing a range the plan does not
    // have would put audio past the picture's last frame.
    let ledger = FrameLedger::new(plan, range.clone())?;
    let mixdown = build_mixdown(plan, root, &ledger, out)?;

    let mut spec = spec.clone();
    spec.audio = mixdown.as_ref().map(|m| {
        crate::encode::AudioInput::new(
            m.path.clone(),
            m.format,
            spec.audio_codec
                .clone()
                .unwrap_or_else(|| audio_codec_for(&spec.container).to_string()),
            spec.audio_bitrate.clone(),
        )
    });

    // One worker count for the whole frame, composite and write boundary alike:
    // both are split by row band on the same `Threads`, so a delivery that asked
    // for one worker count asked for it of both halves.
    let mut encoder = Encoder::open(out, &spec)?.with_threads(renderer.threads());
    let mut frames = 0u64;
    {
        let iterator = renderer.frames(range)?;
        for canvas in iterator {
            let canvas = canvas?;
            encoder.write(&canvas)?;
            frames += 1;
        }
    }
    encoder.finish()?;
    let bytes = std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);
    Ok(RenderReport {
        window,
        view: view.describe(),
        frames,
        decoders_opened: renderer.decoders_opened,
        bytes,
        audio: mixdown.map(|m| m.report),
    })
}

/// The audio codec a container can actually hold, for a caller that named none.
///
/// The fallback, not the decision: `EncodeSpec::audio_codec` is what the
/// document asked for, and this is consulted only when a caller had no document
/// in hand. It exists rather than defaulting to `aac` because getting it wrong is
/// a **post-encode** failure — ffmpeg accepts `aac` into an `mp4` and refuses it
/// into a `mkv` with a container-support error, which is a confusing way to learn
/// a codec list.
fn audio_codec_for(container: &str) -> &'static str {
    match container {
        "wav" => "pcm_s16le",
        "flac" => "flac",
        _ => "aac",
    }
}

/// A mixdown on disk, and what it turned out to be.
struct StagedMixdown {
    path: PathBuf,
    format: crate::audio::AudioFormat,
    report: AudioReport,
}

/// Mix the window and write the result where the encoder can read it.
///
/// `None` for a film with no beds: there is no audio to write, and inventing an
/// empty stream would put a track of silence in a file whose document said the
/// film was silent.
fn build_mixdown(
    plan: &Plan,
    root: &Path,
    ledger: &FrameLedger,
    out: &Path,
) -> Result<Option<StagedMixdown>, ExecError> {
    if plan.beds.is_empty() {
        return Ok(None);
    }
    let format = crate::audio::AudioFormat::default();
    let mix = crate::audio::mixdown::mixdown(
        plan,
        ledger.range(),
        format,
        root,
        Some(plan.audio.integrated_lufs),
    )?;
    // Beside the output rather than in a temp directory: writing outside the
    // project is not allowed here, and the file only has to outlive this call
    // long enough for the encoder to open it.
    let path = sibling(out, "mixdown.f32le");
    crate::audio::codec::encode_raw(&mix.samples, &path, format)?;

    Ok(Some(StagedMixdown {
        path,
        format,
        report: AudioReport {
            origin: mix.origin.0,
            samples: mix.report.samples,
            beds: mix.report.beds,
            peak: mix.report.peak,
            integrated_lufs: mix.loudness,
        },
    }))
}

/// A path beside `out`, so the mixdown is written in one place and named there.
fn sibling(out: &Path, name: &str) -> PathBuf {
    out.parent()
        .map(|d| d.join(name))
        .unwrap_or_else(|| PathBuf::from(name))
}
