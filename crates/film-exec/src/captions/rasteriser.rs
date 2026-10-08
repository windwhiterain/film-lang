//! Turning an ASS document into pixels: libass as a rasteriser, not a compositor.
//!
//! # The seam this file fills
//!
//! Everything in the parent module is pure arithmetic over frames — which cues
//! exist, which frames each covers, which style each wears, and the document they
//! become. What was missing was the step below it: the pixels. That step is a
//! named seam because the obvious way to do it is the execution model this
//! rewrite exists to replace. The old renderer built one `-filter_complex` for
//! the whole film and let FFmpeg own frame flow, ordering and scheduling, which
//! is where its measured 7813 MB peak came from and why a long animated shot
//! could not be split at all.
//!
//! **The prohibition is on FFmpeg owning frame flow, not on FFmpeg being asked
//! to draw text.** So FFmpeg is asked for the narrowest thing it can do: one
//! RGBA overlay per timeline frame, over a synthetic transparent source of the
//! window's own size and rate, and *nothing else*. It never sees a clip, never
//! sees a transition, never decides which frame comes next, and never writes a
//! picture. [`crate::render::Frames`] pulls overlays one at a time and composites
//! them itself, in the working space, at the end of its own loop.
//!
//! libass is a text layout engine. Asking it where a glyph goes is not asking it
//! to composite a film.
//!
//! # One process for the window
//!
//! The shape is a single rasteriser per render window, pulled in lockstep with
//! the video composite — not one per caption. Three things make that the right
//! shape rather than the lazy one:
//!
//! * **It is the only shape that is O(1).** Frames are piped over a
//!   **bounded** channel ([`OVERLAY_BACKLOG`]), so peak memory is a constant
//!   number of overlay frames regardless of window length, film length or cue
//!   count. A per-cue process would hold one overlay per *live* cue, which is
//!   still bounded, but it would also pay a process, an ASS file and a libass
//!   track initialisation per cue.
//! * **It needs one loop, not N.** Every live cue would need its own
//!   in-lockstep reader and its own stacking order. There is exactly one place
//!   in this crate where "which frame is next" is answered, and this keeps it.
//! * **A window with no caption opens nothing.** [`super::window_cues`] is a
//!   question about the *window*, not about the film, so a sparse film and a
//!   window before its first cue both cost zero subprocesses.
//!
//! The cost of the shape is that libass rasterises every frame of the window,
//! including the frames where nothing is on screen. There is deliberately **no
//! test for that number**: a wall-clock assertion in a test suite is a flake
//! waiting for a busy CI box, and the two properties that make it safe are
//! structural rather than temporal — the window with no cue opens nothing
//! (`a_window_that_misses_every_cue_opens_no_rasteriser`), and the stream is
//! piped rather than kept (`OVERLAY_BACKLOG`). The measurement is in the
//! commit that introduced this file.
//!
//! # The three options that are load-bearing
//!
//! Each of these was measured, not assumed, and each fails silently if it is
//! wrong:
//!
//! * **`format=rgba` on the *source*.** libass only produces an alpha channel if
//!   the frames it is handed carry one, and the `ass` filter's `alpha` option
//!   defaults to **false**. Ask a `yuv420p` source — even a fully transparent
//!   one — for an overlay and every pixel comes back opaque black: the captions
//!   are drawn onto an opaque canvas and the alpha channel is gone. Note also
//!   that `format=rgba` has to sit in the **input** filtergraph, not in `-vf`;
//!   in `-vf` the graph's own format negotiation puts a conversion after `ass`
//!   and the alpha is dropped again. Both failures exit 0.
//! * **`alpha=1`.** Off by default, for the same reason.
//! * **A bare filename, with the working directory set.** FFmpeg's filter
//!   argument syntax uses `:` to separate options, so a Windows path — which
//!   leads with a drive letter and is full of backslashes — has to be escaped,
//!   and a wrong escape fails with a message about a track rather than about a
//!   path. [`Rasteriser::open`] writes the document into the render root and
//!   spawns FFmpeg *there*, so the filter argument is a name this file chose and
//!   cannot contain a character that means anything to the parser.
//!
//! # A caption that cannot be drawn is an error
//!
//! Every failure below is loud, and two of them are new error variants rather
//! than a reused one because FFmpeg exits 0 on both:
//!
//! * FFmpeg built without libass refuses the filter graph and exits non-zero:
//!   [`crate::ExecError::ToolFailed`], carrying its own message.
//! * FFmpeg is absent: [`crate::ExecError::ToolMissing`].
//! * FFmpeg ran and drew fewer frames than the window needs:
//!   [`crate::ExecError::CaptionOverlayShort`].
//!
//! The project has already paid for the alternative. A caption that quietly does
//! not appear is indistinguishable from a caption that was never in the cut, and
//! the one thing worse than a missing feature is a missing feature that reports
//! success.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::{self, JoinHandle};

use film_ir::{Fps, Frame};

use crate::colour::WorkingSpace;
use crate::decode::tail;
use crate::plan::Working;
use crate::{Canvas, ExecError, tool_path};

use super::{Captions, document};

/// The pixel format every rasteriser produces: 8-bit RGBA, **straight** alpha.
///
/// Straight rather than premultiplied, and it is worth saying why rather than
/// leaving it to a reader: FFmpeg's `rgba` output carries the glyph colour and a
/// separate coverage, and premultiplying on the way in would quantise the colour
/// of a barely-covered edge pixel to nothing. `over` compositing is exact with
/// straight alpha (`under * (1 - a) + colour * a`), so there is nothing to gain
/// by paying that.
pub const PIX_FMT: &str = "rgba";

/// How many overlay frames the rasteriser may run ahead of the compositor.
///
/// **The memory bound**, and the same argument as [`crate::decode::DecodeConfig`]:
/// an unbounded channel would let the reader drain a whole window's overlays
/// into RAM while the compositor is still on frame 0, and the O(1) claim in the
/// module docs would be false while the code still looked right. Two frames is
/// enough to keep libass busy — it is the slow half — and costs
/// `backlog × width × height × 4` bytes: 25 MB at 1080p, 0.7 MB at a contact
/// sheet's quarter size.
pub const OVERLAY_BACKLOG: usize = 2;

/// One ASS document per live rasteriser, named so two windows open at once in
/// the same process cannot overwrite each other's.
static SCRIPT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// The render window a rasteriser is rasterising for.
///
/// `origin` is carried for one reason: [`Rasteriser::overlay_at`] is asked in
/// **timeline** frames, because that is the only clock this crate has, and a
/// rasteriser that cannot name its first frame could not answer. The *offset
/// arithmetic* still lives in exactly one place — [`super::window_cues`] rebases
/// the cues — so `origin` is used to label the first overlay and never to shift
/// anything. A rasteriser that shifted a cue as well would have two places to get
/// the offset wrong, and forgetting it is the failure that looks like nothing at
/// all: a caption drawn `a` frames early, over the wrong shot, with every frame
/// of the file still the right length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    pub fps: Fps,
    pub width: u32,
    pub height: u32,
    /// The first timeline frame this window covers.
    pub origin: Frame,
    /// Frames in the window, which is also the rasteriser's whole output.
    pub count: Frame,
}

/// What a rasteriser hands back for one frame: an RGBA overlay, **straight** alpha.
#[derive(Debug, Clone, PartialEq)]
pub struct Overlay {
    pub width: u32,
    pub height: u32,
    /// `width * height * 4` bytes, R, G, B, A, non-premultiplied.
    pub rgba: Vec<u8>,
}

impl Overlay {
    pub fn pixels(&self) -> usize {
        (self.width as usize) * (self.height as usize)
    }

    /// How much of the picture this pixel covers, `0.0..=1.0`.
    pub fn alpha_at(&self, index: usize) -> f32 {
        self.rgba[index * 4 + 3] as f32 / 255.0
    }

    /// True when this overlay would not change a single pixel.
    pub fn is_empty(&self) -> bool {
        self.rgba.chunks_exact(4).all(|p| p[3] == 0)
    }

    /// Composite this overlay onto `canvas`, **in the working space the film
    /// declared**.
    ///
    /// The space matters and it is not decoration (SPEC §3). The overlay's
    /// channels are display-referred: libass draws in the document's
    /// `YCbCr Matrix` space and FFmpeg converts that to RGB, so a `0.5` in the
    /// overlay is a gamma-encoded half-light, exactly like the samples
    /// [`crate::decode::to_working`] reads out of a decoder. Compositing it into
    /// a linear-light canvas therefore means *decoding it first*:
    ///
    /// ```text
    /// over = working.decode(stored / 255)
    /// dst  = working.blend(dst, over, stored_alpha / 255)
    /// ```
    ///
    /// Under `gamma_srgb` `decode` is the identity and this is the byte-level
    /// blend a viewer expects. Under `linear` the caption's colour is mixed in
    /// linear light, which is the only arithmetic that is correct about two
    /// half-lights making one. The interpolation itself is **not** re-derived
    /// here: it is [`WorkingSpace::blend`], the same one every dissolve in the
    /// film uses, so "the two working spaces differ only at the boundaries"
    /// stays true of captions as well as of layers.
    ///
    /// A size mismatch is an error rather than a crop. An overlay that does not
    /// cover the canvas would composite into the corner and leave the rest of the
    /// picture silently un-captioned.
    pub fn composite_onto(&self, canvas: &mut Canvas, working: Working) -> Result<(), ExecError> {
        if self.width != canvas.width || self.height != canvas.height {
            return Err(ExecError::CaptionOverlaySize {
                overlay: (self.width, self.height),
                canvas: (canvas.width, canvas.height),
            });
        }
        let space: WorkingSpace = working.as_colour();
        // One `decode` per channel per pixel rather than per frame: the transfer
        // function is a `powf`, and it is the whole difference between compositing
        // in linear light and compositing on encoded values.
        let to_f32 = 1.0 / 255.0;
        for i in 0..self.pixels().min(canvas.pixels()) {
            let alpha = self.rgba[i * 4 + 3] as f32 * to_f32;
            if alpha == 0.0 {
                continue;
            }
            for channel in 0..3 {
                let over = space.decode(self.rgba[i * 4 + channel] as f32 * to_f32);
                let dst = &mut canvas.rgb[i * 3 + channel];
                *dst = space.blend(*dst, over, alpha);
            }
        }
        Ok(())
    }
}

/// A live rasterising session: one FFmpeg subprocess carrying libass, pulled in
/// lockstep with the video composite.
///
/// The lifecycle is [`crate::decode::Decoder`'s](crate::decode::Decoder) —
/// opened lazily at the window, one bounded channel, one frame held — for one
/// reason: it is the shape this crate already proved O(1).
#[derive(Debug)]
pub struct Rasteriser {
    child: Child,
    frames: Receiver<Vec<u8>>,
    stderr: Option<JoinHandle<String>>,
    /// The timeline frame the *next* overlay off the channel belongs to.
    next: Frame,
    /// The last frame produced, so a repeated query can be answered without
    /// asking the subprocess again. One frame.
    held: Option<(Frame, Overlay)>,
    width: u32,
    height: u32,
    frame_bytes: usize,
    /// The document handed to libass, removed when this rasteriser ends.
    script: PathBuf,
    finished: bool,
}

impl Rasteriser {
    /// Start rasterising `cues` for `window`, writing the document into `work_dir`.
    ///
    /// `cues` must already be rebased onto the window by
    /// [`super::window_cues`] — the *offset* arithmetic belongs there and only
    /// there. `window.origin` is used to label the first overlay so that
    /// [`Rasteriser::overlay_at`] can be asked in timeline frames; it is never
    /// used to shift anything.
    ///
    /// `work_dir` is the render root. It exists because libass reads a *file* and
    /// the filter argument cannot safely carry a path — see the module docs.
    pub fn open(
        window: Window,
        cues: &[Captions],
        work_dir: &Path,
    ) -> Result<Rasteriser, ExecError> {
        // Defensive: `Renderer::open_captions` cannot reach this, because a window
        // with no frames rebases every cue away and so has nothing to open. The
        // error is framed the same way as the short-pipe case it resembles, since
        // a caller who gets here has exactly that problem.
        if window.count.0 <= 0 {
            return Err(ExecError::CaptionOverlayShort {
                produced: Frame(window.origin.0 - 1),
                wanted: window.origin,
            });
        }
        // `<pid>-<n>.ass`: the pid so two processes sharing a render root cannot
        // collide, the counter so two windows in one process cannot. The filter
        // argument below is this name, and it deliberately contains no character
        // the filter-argument parser treats as syntax.
        let name = format!(
            "{}-{n}.ass",
            std::process::id(),
            n = SCRIPT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        );
        let script = work_dir.join(&name);
        // The document, written by the same function `--plan-only` publishes it
        // with, so the pixels and the audit cannot disagree.
        std::fs::write(
            &script,
            document(cues, window.fps, window.width, window.height),
        )?;

        let args = raster_args(window, &name);
        let exe = tool_path("ffmpeg")?;
        let frame_bytes = (window.width as usize) * (window.height as usize) * 4;
        let started = Self::spawn(&exe, &args, work_dir, window, frame_bytes, &script);
        match started {
            Ok(rasteriser) => Ok(rasteriser),
            Err(e) => {
                let _ = std::fs::remove_file(&script);
                Err(e)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn(
        exe: &Path,
        args: &[String],
        work_dir: &Path,
        window: Window,
        frame_bytes: usize,
        script: &Path,
    ) -> Result<Rasteriser, ExecError> {
        let mut child = Command::new(exe)
            .args(args)
            // FFmpeg is started *in the render root* so that the filter argument
            // is a bare filename. See the module docs: this is what removes the
            // need to escape a Windows path.
            .current_dir(work_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(ExecError::Io)?;

        let stdout = child
            .stdout
            .take()
            .expect("stdout was piped at spawn; nothing else can take it");
        let (tx, rx) = sync_channel::<Vec<u8>>(OVERLAY_BACKLOG);
        // Detached on purpose, for the reason `decode.rs` gives: this thread holds
        // the only other end of the child's stdout, so joining it would mean
        // `Drop` cannot return while a reader is blocked on a still-open pipe.
        thread::Builder::new()
            .name("captions".to_string())
            .spawn(move || read_overlays(stdout, tx, frame_bytes))
            .map_err(ExecError::Io)?;

        let stderr = child.stderr.take().map(|mut err| {
            thread::Builder::new()
                .name("captions-log".to_string())
                .spawn(move || {
                    let mut text = String::new();
                    let _ = err.read_to_string(&mut text);
                    text
                })
                .expect("a stderr reader thread is spawnable once stdout's was")
        });

        Ok(Rasteriser {
            child,
            frames: rx,
            stderr,
            next: window.origin,
            held: None,
            width: window.width,
            height: window.height,
            frame_bytes,
            script: script.to_path_buf(),
            finished: false,
        })
    }

    /// The timeline frame the next overlay off the channel will be.
    pub fn cursor(&self) -> Frame {
        self.next
    }

    /// The overlay for timeline frame `timeline`.
    ///
    /// Timeline frames and overlay frames differ by exactly `origin`, because
    /// [`super::window_cues`] rebased the cues onto the window. So this is a
    /// pull, not a seek. Frames only advance: a backwards request is
    /// [`crate::ExecError::BackwardsQuery`] rather than a silent restart, because
    /// it means the caller's frame order is wrong and a plausible-looking picture
    /// would hide that. A window that starts past a cue's first frame *skips*
    /// forward rather than being handed the wrong overlay; the pull loop is
    /// sequential so the skip is 0 in practice, and being wrong about that costs
    /// nothing but a few discarded frames.
    pub fn overlay_at(&mut self, timeline: Frame) -> Result<&Overlay, ExecError> {
        // The hold case, checked without holding a borrow across the work below.
        if self
            .held
            .as_ref()
            .is_some_and(|(frame, _)| *frame == timeline)
        {
            let (_, overlay) = self.held.as_ref().expect("checked just above");
            return Ok(overlay);
        }
        if timeline < self.next {
            return Err(ExecError::BackwardsQuery {
                from: self.next.0,
                to: timeline.0,
            });
        }
        let wanted = (timeline.0 - self.next.0 + 1) as u64;
        let mut last: Vec<u8> = Vec::with_capacity(self.frame_bytes);
        for _ in 0..wanted {
            match self.frames.recv() {
                Ok(bytes) => {
                    last = bytes;
                    self.next = Frame(self.next.0 + 1);
                }
                Err(_) => {
                    return Err(ExecError::CaptionOverlayShort {
                        produced: Frame(self.next.0 - 1),
                        wanted: timeline,
                    });
                }
            }
        }
        let overlay = Overlay {
            width: self.width,
            height: self.height,
            rgba: last,
        };
        self.held = Some((timeline, overlay));
        Ok(&self.held.as_ref().expect("just stored").1)
    }

    /// Close the session, reporting a non-zero exit as an error.
    ///
    /// Draining first matters for the same reason it does in
    /// [`crate::decode::Decoder::finish`]: the subprocess may still be writing
    /// overlays nobody will read, and killing it instead would turn a clean
    /// render into a reported failure.
    pub fn finish(mut self) -> Result<(), ExecError> {
        while self.frames.recv().is_ok() {}
        let status = self.child.wait().map_err(ExecError::Io)?;
        self.finished = true;
        let _ = std::fs::remove_file(&self.script);
        let stderr = self.take_log();
        if !status.success() {
            return Err(ExecError::ToolFailed {
                tool: "ffmpeg".to_string(),
                code: status.code().unwrap_or(-1),
                stderr: tail(&stderr),
            });
        }
        Ok(())
    }

    fn take_log(&mut self) -> String {
        self.stderr
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_default()
    }
}

impl Drop for Rasteriser {
    /// Abandoning a window must not leave libass laying out a film nobody is
    /// watching. Kill before wait, for the reason `decode.rs` gives.
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        let _ = std::fs::remove_file(&self.script);
    }
}

/// The caption rasteriser's command line, spelled once.
///
/// Two options here are the difference between an overlay and an opaque black
/// rectangle, and both default the wrong way (see the module docs):
///
/// * the source carries `format=rgba`, **inside the input filtergraph**. In
///   `-vf` the graph's format negotiation inserts a conversion after `ass` and
///   the alpha channel is dropped again, with exit code 0.
/// * `alpha=1`, which is `false` by default.
///
/// The source is synthetic and its only job is to be the right size at the right
/// rate with nothing in it: libass scales the document's `PlayResX`/`PlayResY`
/// to the frames it is given, and this project builds the document for exactly
/// this window's size, so there is no scaling and no second opinion about it.
pub fn raster_args(window: Window, script_name: &str) -> Vec<String> {
    let source = format!(
        "color=c=black@0.0:s={}x{}:r={},format=rgba",
        window.width, window.height, window.fps
    );
    let filter = format!("ass=filename={script_name}:alpha=1");
    vec![
        "-hide_banner".into(),
        "-nostats".into(),
        "-loglevel".into(),
        "error".into(),
        // The compositor owns this process's stdin; FFmpeg must not read it.
        "-nostdin".into(),
        "-y".into(),
        "-f".into(),
        "lavfi".into(),
        "-i".into(),
        source,
        "-vf".into(),
        filter,
        // The window's length, which is also what makes the subprocess finish on
        // its own: a rasteriser that has drawn the last frame the compositor
        // asked for has nothing left to do.
        "-frames:v".into(),
        window.count.0.to_string(),
        "-pix_fmt".into(),
        PIX_FMT.into(),
        "-f".into(),
        "rawvideo".into(),
        "pipe:1".into(),
    ]
}

fn read_overlays(mut stdout: ChildStdout, tx: SyncSender<Vec<u8>>, frame_bytes: usize) {
    loop {
        let mut frame = vec![0u8; frame_bytes];
        if stdout.read_exact(&mut frame).is_err() {
            break;
        }
        if tx.send(frame).is_err() {
            // The receiver is gone: the window ended or failed, and nobody is
            // going to read the rest of the overlays.
            break;
        }
    }
}
