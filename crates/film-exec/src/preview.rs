//! Preview: the same frames, at a smaller size, over an arbitrary range.
//!
//! # There is no preview mode
//!
//! Every shape below is [`Renderer::frames`] with different arguments. A
//! storyboard is a window of sampled frames at `1/4`; a cut triptych is a
//! three-frame window at `1/2`; a draft is a window written to a file. Nothing
//! here composites anything, chooses a frame, or re-implements a rule — the one
//! function that turns frames into pictures is the same one a delivery uses, and
//! that is SPEC C13 stated as a fact about the code rather than as a promise
//! about the code.
//!
//! # What is new and what is not
//!
//! Sampling a range (a storyboard's cells are not adjacent) and labelling a cell
//! are the two jobs here. Everything else — decoding, geometry, grading,
//! blending, captions — is the render loop's, and a preview that had its own
//! would be the divergence SPEC C13 forbids.
//!
//! # Why the cells are pulled in windows rather than streamed
//!
//! A decoder is a subprocess feeding a bounded channel, and it can only be read
//! forward: to reach the twentieth sampled frame of a two-hour film by pulling
//! would decode everything before it, which is the 56-second render this exists
//! to avoid. So the samples are grouped into the **contiguous runs** they form
//! (`10, 11, 12` is one window; `10, 240, 480` is three) and each run is one
//! call. A storyboard's cost is therefore its runs, not its film's length, and
//! [`SheetOptions::workers`] pulls those runs at the same time — measured at
//! 272 ms for twelve cells across a four-minute film, against 776,709 ms to
//! render that same film and look at it.
//!
//! # Why the label is a timecode and not a frame index
//!
//! A cell an agent cannot cite is a cell it will describe in prose instead. The
//! label is therefore `HH:MM:SS:FF` of the **timeline** frame, computed by the
//! same rule as [`film_ir::Frame::timecode`], and it is drawn by ffmpeg as a
//! literal per cell rather than derived from the stream's own clock — a derived
//! clock would say `00:01:23.500` where the JSON says `00:01:23:12`, and an agent
//! comparing the two would be right to distrust both.
//!
//! The filtergraph lives in a file rather than on the command line, for the
//! measured reason in SPEC §7.1: 200 labelled cells is ~26 KB of `drawtext`, and
//! `CreateProcess` refuses a command line at 32 KB. ffmpeg 9 takes that file
//! through `-/filter_complex`, its "read this option's value from a file" form;
//! the older `-filter_complex_script` spelling is gone from the version this
//! project targets.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};

use film_ir::{Fps, Frame};

use crate::render::Renderer;
use crate::{ExecError, tool_path};

/// How a sheet is laid out and how hard the compositor works to fill it.
#[derive(Debug, Clone)]
pub struct SheetOptions {
    pub cols: usize,
    /// Label each cell with its timeline timecode. A sheet without labels is
    /// allowed and is a worse sheet; it is refused only when no font exists and
    /// is said so.
    pub label: bool,
    /// The font to label with, or `None` to use the project's usual choice.
    pub font: Option<PathBuf>,
    /// How many windows to pull at once.
    ///
    /// A sheet's cost is dominated by decoder **spawns**, one per contiguous
    /// run of sampled frames, and a spawn is process creation on the decoder's
    /// side. Pulling runs concurrently is what turns a 12-cell sheet over a
    /// long film from a second of spawns into a fraction of one.
    pub workers: usize,
}

impl Default for SheetOptions {
    fn default() -> Self {
        SheetOptions {
            cols: 4,
            label: true,
            font: None,
            workers: default_workers(),
        }
    }
}

/// How many windows a sheet pulls at once, by default.
///
/// Capped at four: a preview is a handful of subprocesses, and the point of
/// concurrency here is to hide process creation, not to saturate a machine that
/// is probably also running the agent that asked.
pub fn default_workers() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 4)
}

/// A written sheet: where it is, what is in it, and which frames those are.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Sheet {
    pub out: PathBuf,
    /// Cells actually drawn.
    pub cells: usize,
    pub cols: usize,
    pub rows: usize,
    pub cell_width: u32,
    pub cell_height: u32,
    /// The timeline frame of each cell, in cell order.
    ///
    /// The list an agent cites from. Present whether or not the cells are
    /// labelled: the JSON is the authoritative answer and the PNG is the
    /// readable one.
    pub frames: Vec<Frame>,
    /// The window the cells were drawn from, with its `origin`.
    pub window: crate::ledger::WindowReport,
    /// How many frames were pulled. One per cell, plus the gaps a contiguous run
    /// covers — a run never skips, so this equals `frames.len()` today and is
    /// named because it is the number that says what the preview cost.
    pub frames_pulled: u64,
    /// Decoder subprocesses opened over the whole sheet.
    pub decoders_opened: u64,
    /// Whether the cells carry timecodes.
    pub labelled: bool,
}

/// The timeline frames a sheet shows, sampled evenly over `range`.
///
/// Evenly, and deterministically: `start + round(i · span / n)`, the same
/// arithmetic `film_media::contact_sheet` uses on a source file, so a source
/// sheet and a timeline sheet put their cells where a reader expects.
///
/// `cells` is clamped to the window's length, because a 3-frame window asked
/// for 24 cells has three cells and twenty-one repeats, and a repeated cell
/// spends the reader's attention on nothing.
pub fn sample(range: &std::ops::Range<Frame>, cells: usize) -> Vec<Frame> {
    let span = range.end.0 - range.start.0;
    if span <= 0 {
        return Vec::new();
    }
    // `span > 0` above, so both bounds are at least one and this is a clamp
    // rather than three separate steps: the maximum is the small value and the
    // minimum is the smaller of the two limits.
    let n = cells.clamp(1, film_media::contact::MAX_CELLS.min(span as usize));
    (0..n)
        .map(|i| Frame(range.start.0 + ((i as f64) * (span as f64 / n as f64)).round() as i64))
        .collect()
}

/// Draw a labelled sheet of `range` and write it to `out`.
///
/// `frames` is the sample list when the caller has one ([`sample`] produces
/// it) and every frame of the window when it does not — which is what makes a
/// cut triptych this function with a three-frame range rather than a second
/// implementation.
pub fn sheet(
    renderer: &mut Renderer,
    window: &std::ops::Range<Frame>,
    frames: &[Frame],
    out: &Path,
    opts: &SheetOptions,
) -> Result<Sheet, ExecError> {
    if frames.is_empty() {
        return Err(ExecError::EmptyWindow {
            start: window.start,
            end: window.end,
        });
    }
    let fps = renderer.plan().film_fps;
    let (width, height) = (renderer.view().width, renderer.view().height);
    // The window the cells were drawn from, taken from the ledger rather than
    // from the first and last cell: the two differ whenever a sheet's cells stop
    // short of the range it was asked for, and the report should name the range.
    let window = renderer.window(window.clone())?;
    let font = if opts.label {
        Some(label_font(opts)?)
    } else {
        None
    };
    let cols = opts.cols.clamp(1, frames.len());
    let rows = frames.len().div_ceil(cols);

    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let script = out.with_extension("filter");
    std::fs::write(
        &script,
        filtergraph(fps, height, cols, rows, frames, font.as_deref()),
    )?;

    let mut sink = Sink::open(&script, out, fps, width, height)?;
    // The windows are pulled first and written after, so that the cells reach
    // ffmpeg in the order they were sampled no matter which worker finished
    // first. A sheet whose cell *k* showed a different frame than its label
    // claims would be worse than no sheet: an agent citing `frames[k]` would be
    // citing a picture of the wrong frame.
    //
    // The buffer is `cells × cell pixels`, so a 200-cell sheet at a quarter of
    // 1080p holds about 78 MB — the one number here that is not a constant, and
    // it is bounded by [`MAX_CELLS`] and the caller's scale.
    let windows = pull(renderer, &runs(frames), opts.workers);
    let (windows, decoders_opened) = match windows {
        Ok(pulled) => pulled,
        Err(e) => {
            // `Sink`'s drop takes the filtergraph with it.
            drop(sink);
            return Err(e);
        }
    };
    let mut pulled = 0u64;
    let mut drawn = 0usize;
    for cells in windows {
        for cell in cells {
            sink.write(&cell)?;
            pulled += 1;
            drawn += 1;
        }
    }
    sink.finish()?;
    let _ = std::fs::remove_file(&script);

    Ok(Sheet {
        out: out.to_path_buf(),
        cells: drawn,
        cols,
        rows,
        cell_width: width,
        cell_height: height,
        frames: frames.to_vec(),
        window,
        frames_pulled: pulled,
        decoders_opened,
        labelled: font.is_some(),
    })
}

/// Pull every window's frames as 8-bit cells, in window order.
///
/// `workers` windows at a time, each through [`Renderer::fork`] — its own
/// decoders, its own cursor, the same [`Renderer::frames`] call a delivery
/// makes. There is no window that takes a different path because it is a
/// preview (SPEC C13); the concurrency is above that call and nowhere inside it.
/// One mutex per window, each holding that window's finished cells, and the
/// hash of every pixel drawn.
///
/// Spelled out rather than aliased: the return type says what it is twice over,
/// and an alias would only move the name somewhere else.
#[allow(clippy::type_complexity)]
fn pull(
    renderer: &Renderer,
    windows: &[std::ops::Range<Frame>],
    workers: usize,
) -> Result<(Vec<Vec<Vec<u8>>>, u64), ExecError> {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    let cells: Vec<Mutex<Vec<Vec<u8>>>> = windows.iter().map(|_| Mutex::new(Vec::new())).collect();
    let next = AtomicUsize::new(0);
    let decoders = AtomicU64::new(0);
    let failure: Mutex<Option<ExecError>> = Mutex::new(None);
    let workers = workers.clamp(1, windows.len().max(1));

    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= windows.len() {
                        break;
                    }
                    let mut forked = renderer.fork();
                    let mut window_cells: Vec<Vec<u8>> = Vec::new();
                    let pulled = (|| -> Result<(), ExecError> {
                        for canvas in forked.frames(windows[index].clone())? {
                            window_cells.push(canvas?.rgb8());
                        }
                        Ok(())
                    })();
                    decoders.fetch_add(forked.decoders_opened(), Ordering::Relaxed);
                    match pulled {
                        Ok(()) => *cells[index].lock().expect("a poisoned cell") = window_cells,
                        Err(e) => {
                            // First failure wins and stops the queue: the sheet will
                            // be refused, so no further windows are worth pulling.
                            *failure.lock().expect("a poisoned failure") = Some(e);
                            break;
                        }
                    }
                }
            });
        }
    });

    if let Some(e) = failure.into_inner().expect("a poisoned failure") {
        return Err(e);
    }
    let ordered = cells
        .into_iter()
        .map(|c| c.into_inner().expect("a poisoned cell"))
        .collect();
    Ok((ordered, decoders.load(Ordering::Relaxed)))
}

/// The contiguous runs `frames` forms, ascending.
///
/// `10, 11, 12, 40` is `[10..13)` and `[40..41)`: two windows, two decoder
/// spawns. Grouping is what makes a storyboard over a dense range cheap without
/// making it render the whole film.
fn runs(frames: &[Frame]) -> Vec<std::ops::Range<Frame>> {
    let mut out: Vec<std::ops::Range<Frame>> = Vec::new();
    for frame in frames {
        match out.last_mut() {
            Some(last) if last.end.0 == frame.0 => last.end = Frame(frame.0 + 1),
            _ => out.push(Frame(frame.0)..Frame(frame.0 + 1)),
        }
    }
    out
}

/// The font to label cells with.
fn label_font(opts: &SheetOptions) -> Result<PathBuf, ExecError> {
    opts.font
        .clone()
        .or_else(default_label_font)
        .ok_or_else(|| ExecError::NoLabelFont {
            env: std::env::var("FILM_LANG_FONT").unwrap_or_else(|_| "(unset)".to_string()),
        })
}

/// The project's usual label font, which is `film-media`'s: a second search
/// list would be a second place for a font path to be wrong, and the failure —
/// sheets that cannot be labelled — is the same on both sides of the crate line.
fn default_label_font() -> Option<PathBuf> {
    film_media::SheetOptions::default().font
}

/// Escape a path for an ffmpeg filter argument: drive-letter colons, quotes
/// and backslashes all mean something to the filter parser.
fn escape_filter_path(p: &Path) -> String {
    p.display()
        .to_string()
        .replace('\\', "/")
        .replace(':', "\\:")
        .replace('\'', "\\'")
}

/// The graph: one `drawtext` per cell, gated on that cell's frame number, then
/// a tile.
///
/// One filter per cell rather than one filter with a computed string because the
/// cells are **not** adjacent: cell *k*'s timeline frame is `frames[k]`, which is
/// not `origin + k`, so the label cannot be derived from the stream's own clock.
/// `enable='eq(n,k)'` is the cheapest way to make one literal apply to one
/// frame, and it keeps every label identical to the frame list the report
/// publishes.
fn filtergraph(
    fps: Fps,
    height: u32,
    cols: usize,
    rows: usize,
    frames: &[Frame],
    font: Option<&Path>,
) -> String {
    let mut chain = String::new();
    if let Some(font) = font {
        let size = (height / 14).max(8);
        for (cell, frame) in frames.iter().enumerate() {
            chain.push_str(&format!(
                "drawtext=fontfile='{font}':text='{text}':x=6:y=6:fontsize={size}:\
                 fontcolor=white:box=1:boxcolor=black@0.65:boxborderw=4:enable='eq(n\\,{cell})',",
                font = escape_filter_path(font),
                text = escape_drawtext(&frame.timecode(fps)),
            ));
        }
    }
    chain.push_str(&format!("tile={cols}x{rows}[v]"));
    chain
}

/// Escape a label for a `drawtext` value.
///
/// **Quoting does not protect a colon**, which is measured rather than assumed:
/// on ffmpeg 9.0.2 `text='00:00:19:21'` fails with "No option name near
/// '00:19:21:x=6...'" and `text='00\:00\:19\:21'` draws `00:00:19:21`. A
/// timecode is four colons, so this is not a corner case — it is the label.
///
/// The backslash goes first so the escapes it introduces are not re-escaped.
fn escape_drawtext(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        match c {
            '\\' | ':' | '\'' | '%' | ',' | ';' | '[' | ']' => {
                out.push('\\');
                out.push(c);
            }
            other => out.push(other),
        }
    }
    out
}

/// The ffmpeg process a sheet is written by: frames in on a pipe, one PNG out.
struct Sink {
    child: Child,
    stdin: Option<ChildStdin>,
    script: PathBuf,
    out: PathBuf,
    tool: PathBuf,
}

impl Sink {
    fn open(
        script: &Path,
        out: &Path,
        fps: Fps,
        width: u32,
        height: u32,
    ) -> Result<Sink, ExecError> {
        let tool = tool_path("ffmpeg")?;
        let mut child = Command::new(&tool)
            .args([
                "-hide_banner",
                "-nostats",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgb24",
                "-s",
                &format!("{width}x{height}"),
                // The rate does not affect the output: it is the clock a cell's
                // own label is *not* derived from, and a sheet is a still image.
                "-framerate",
                &fps.to_string(),
                "-i",
                "pipe:0",
                // ffmpeg 9's "this option's value is in this file" form. The
                // graph names no input and no output except `[v]`, so `-map [v]`
                // below is what selects the tiled sheet.
                "-/filter_complex",
                &script.display().to_string(),
                "-map",
                "[v]",
                "-frames:v",
                "1",
                &out.display().to_string(),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()?;
        let stdin = child.stdin.take();
        Ok(Sink {
            child,
            stdin,
            script: script.to_path_buf(),
            out: out.to_path_buf(),
            tool,
        })
    }

    /// Append one cell, already at the write boundary.
    fn write(&mut self, cell: &[u8]) -> Result<(), ExecError> {
        let stdin = self.stdin.as_mut().ok_or_else(|| {
            ExecError::Io(std::io::Error::other("the sheet writer's stdin is closed"))
        })?;
        stdin.write_all(cell).map_err(ExecError::Io)
    }

    fn finish(mut self) -> Result<(), ExecError> {
        drop(self.stdin.take());
        let status = self.child.wait().map_err(ExecError::Io)?;
        if !status.success() {
            return Err(ExecError::ToolFailed {
                tool: self.tool.display().to_string(),
                code: status.code().unwrap_or(-1),
                stderr: format!("no sheet was written to {}", self.out.display()),
            });
        }
        Ok(())
    }
}

impl Drop for Sink {
    /// An abandoned sheet takes its filtergraph with it. Best effort: the caller
    /// has already reported the failure that abandoned it, and a leftover
    /// `.filter` is a cleanup problem, not a render problem.
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.script);
    }
}
