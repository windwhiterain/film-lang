//! FFmpeg as a codec: decode one live source at a time, into full chroma.
//!
//! FFmpeg survives this rewrite as a codec. It is not asked to composite, and it
//! is not asked to decide anything this crate should be deciding.
//!
//! # Backpressure is the memory bound
//!
//! The claim is that peak memory is `O(live layers)` and does not move with film
//! length, and it is true because of this module — specifically because the
//! channel is **bounded** ([`DecodeConfig::backlog`]).
//!
//! The reader thread reads `ffmpeg`'s stdout as fast as `ffmpeg` will write it and
//! hands whole frames to the compositor over `sync_channel(backlog)`. With a
//! bound of *N*, at most *N* frames sit between the subprocess and the pull loop at
//! any moment, so a reader cannot drain a four-minute asset into RAM while the
//! compositor is still on frame 0. `send` blocks instead. **An unbounded channel
//! would change no line of this file except the bound, and would make the entire
//! premise false while the code still looked correct** — it is the single most
//! important number in the module, and `tests/memory.rs` is what measures it.
//!
//! # Chroma never enters the compositor (SPEC C15)
//!
//! The decode boundary asks for `yuv444p16le`: full chroma, 16-bit, planar. The
//! compositor sees RGB from then on. A 4:2:0 path would put a chroma
//! upconversion decision in the middle of the compositor, where it would have to
//! be re-answered by every blend and every resample.
//!
//! # Every colour decision is stated, never inferred
//!
//! `ffmpeg`'s `scale` filter exposes `in_range`, `out_range`, `in_color_matrix`,
//! `out_color_matrix`, `in_h_chr_pos` and `in_v_chr_pos`, and **every one of them
//! defaults to `auto`**. Relying on `auto` here is the exact failure this project
//! exists to prevent: FFmpeg behaving correctly while quietly doing something
//! else, exiting 0, writing a valid file. It has already done it three times — an
//! expression evaluator that froze `n` on every frame, an `image2` demuxer that
//! truncated a sequence with a hole in its numbering, `sendcmd` landing frames at
//! irregular offsets. All exit code 0. All valid files.
//!
//! So the matrix, the range and the chroma siting are all named, from the plan's
//! [`SourceColour`], and the filter is assembled in one place so no caller can add
//! a chain that drops one. (The option names are `in_*`, not `src_*`; the
//! `src_*` / `dst_*` spellings are the swscale AVOptions underneath, which `scale`
//! re-exposes for the same settings. Verified against `ffmpeg -h filter=scale` on
//! ffmpeg 9.0.2.)

use std::io::Read;
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::{self, JoinHandle};

use film_ir::Frame;

use crate::colour::{Rgb, Yuv};
use crate::plan::{
    Layer, SourceColour, chroma_siting, code_range, matrix_name, range_name, yuv_matrix,
};
use crate::sequence::SequenceInput;
use crate::{Canvas, ExecError, Working, tool_path};

/// The pixel format every decoder produces. Full chroma, 16-bit, planar.
pub const PIX_FMT: &str = "yuv444p16le";

/// How much the decoder is allowed to run ahead of the compositor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeConfig {
    /// Frames buffered per live source. **This is the memory bound.**
    ///
    /// Two frames is enough to keep a subprocess busy while the compositor
    /// composites, and it caps a live source at `backlog × width × height × 6`
    /// bytes — 24.9 MB at 1080p, 0.7 MB at a contact sheet's quarter size. One is
    /// enough for correctness and worse for throughput; a larger value is paid for
    /// in the peak-memory measurement and nowhere else.
    pub backlog: usize,
    /// `swscale` flags for an upscale or a same-size conversion.
    pub flags_up: String,
    /// `swscale` flags for a downscale.
    ///
    /// `area`, not the default `bicubic`, because bicubic on a reduction aliases:
    /// a cut from a magnified shot would arrive shimmering. Named rather than
    /// defaulted, so the choice is visible.
    pub flags_down: String,
}

impl Default for DecodeConfig {
    fn default() -> Self {
        DecodeConfig {
            backlog: 2,
            flags_up: "bicubic".to_string(),
            flags_down: "area".to_string(),
        }
    }
}

/// One decoded frame, still in the decoder's own format.
#[derive(Debug, Clone, PartialEq)]
pub struct RawFrame {
    /// `width × height` samples per plane, three planes, planar, 16-bit.
    pub y: Vec<u16>,
    pub u: Vec<u16>,
    pub v: Vec<u16>,
    pub width: u32,
    pub height: u32,
}

impl RawFrame {
    /// Split a planar little-endian frame into its three planes.
    pub fn from_bytes(bytes: &[u8], width: u32, height: u32) -> RawFrame {
        let count = (width as usize) * (height as usize);
        let plane = |offset: usize| -> Vec<u16> {
            bytes[offset..offset + count * 2]
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect()
        };
        RawFrame {
            y: plane(0),
            u: plane(count * 2),
            v: plane(count * 4),
            width,
            height,
        }
    }

    pub fn pixels(&self) -> usize {
        (self.width as usize) * (self.height as usize)
    }

    /// The bytes one plane occupies.
    pub fn plane_bytes(&self) -> usize {
        self.pixels() * 2
    }

    /// One pixel's luma code, narrowed to 8 bits.
    ///
    /// A shift, not a divide: the top 8 bits are what an 8-bit `yuv444p`
    /// consumer would have read, and the shift is exact.
    pub fn y_at(&self, index: usize) -> u8 {
        at8(self.y[index])
    }

    pub fn u_at(&self, index: usize) -> u8 {
        at8(self.u[index])
    }

    pub fn v_at(&self, index: usize) -> u8 {
        at8(self.v[index])
    }
}

/// A 16-bit code as the 8-bit code an 8-bit consumer would have read.
///
/// **One definition, two callers.** The accessors above and the banded read
/// boundary below both narrow a code, and a copy of `>> 8` in the second place
/// would be a second answer to "what does the top half of this sample mean".
fn at8(code: u16) -> u8 {
    (code >> 8) as u8
}

/// Convert a decoded frame into working-space RGB.
pub fn to_working(frame: &RawFrame, colour: SourceColour, working: Working, out: &mut [f32]) {
    to_working_planes(
        &frame.y,
        &frame.u,
        &frame.v,
        colour,
        working,
        out,
        frame.pixels(),
    );
}

/// The read boundary, for `pixels` samples of three planes into interleaved RGB.
///
/// Both sides are the same band: the three plane slices are the band's samples
/// and `out` is the band's interleaved triples, so the index into one is the
/// index into the others. A whole frame is the same call with `pixels` set to all
/// of them, which is why there is one implementation rather than a whole-frame
/// one beside a banded one — and why a composited frame cannot depend on how many
/// workers produced it.
pub fn to_working_planes(
    y: &[u16],
    u: &[u16],
    v: &[u16],
    colour: SourceColour,
    working: Working,
    out: &mut [f32],
    pixels: usize,
) {
    let matrix = yuv_matrix(colour.matrix);
    let range = code_range(colour.range);
    let working = working.as_colour();
    for i in 0..pixels {
        let Rgb { r, g, b } = matrix.yuv_to_rgb(Yuv {
            y: range.decode_luma(at8(y[i])),
            cb: range.decode_chroma(at8(u[i])),
            cr: range.decode_chroma(at8(v[i])),
        });
        out[i * 3] = working.decode(r);
        out[i * 3 + 1] = working.decode(g);
        out[i * 3 + 2] = working.decode(b);
    }
}

/// Paint a working-space RGB layer onto a canvas, opaquely.
///
/// The hard cut, and correct as such — this was the whole compositor in Phase 2.
/// It is not what the render loop calls any more: [`crate::blend::paint_into`]
/// took over with the alpha a transition brings, and an opaque copy left beside it
/// is a second way to paint a layer, one of which is wrong for every join in the
/// film.
#[allow(dead_code)]
pub fn paint(canvas: &mut Canvas, layer: &[f32]) {
    let n = canvas.pixels().min(layer.len() / 3);
    canvas.rgb[..n * 3].copy_from_slice(&layer[..n * 3]);
}

/// A live decode session: one ffmpeg subprocess, positioned at a source frame.
#[derive(Debug)]
pub struct Decoder {
    child: Child,
    frames: Receiver<Vec<u8>>,
    stderr: Option<JoinHandle<String>>,
    width: u32,
    height: u32,
    frame_bytes: usize,
    /// The source frame the *next* frame off the channel will be.
    next_source: Frame,
    /// The last frame produced, so a timeline slower than the source can repeat
    /// it without decoding again. One frame per live source.
    held: Option<(Frame, RawFrame)>,
    asset: String,
    clip: String,
    finished: bool,
}

impl Decoder {
    /// Start decoding `layer`'s asset at `from`, scaled to `width` x `height`.
    ///
    /// `from` is a source frame in the asset's own rate, and the seek is exact:
    /// measured on this machine (ffmpeg 9.0.2), `-ss` before `-i` with the default
    /// accurate seek yields a frame byte-identical to `select=eq(n,N)` on the same
    /// asset. So a range render opens a decoder at the frame it needs and never
    /// decodes the frames before it — which is what makes a preview of `[a, b)`
    /// cost `b - a` frames instead of `b`.
    ///
    /// Eight parameters is a lot, and every one of them is a different thing the
    /// caller has to know anyway: which layer, which asset on disk, which frame,
    /// at what size, in which working space, with which tool, and which clip to
    /// name in a failure. A context struct would be one more thing to construct
    /// and would hide exactly the arguments a reader needs to see side by side.
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        layer: &Layer,
        root: &Path,
        from: Frame,
        width: u32,
        height: u32,
        config: &DecodeConfig,
        clip: &str,
        sequence: Option<&SequenceInput>,
    ) -> Result<Decoder, ExecError> {
        let path = root.join(&layer.asset_path);
        // A frame sequence's path is a *pattern* and never exists as a file, so
        // the `is_file` check that catches a typo for every other asset is not a
        // valid question here. Its own check is the one in `crate::sequence`:
        // the pattern was resolved from the files, which is a stronger statement
        // than "a file with this name exists".
        if sequence.is_none() && !path.is_file() {
            return Err(ExecError::ToolMissing(layer.asset_path.clone()));
        }
        let args = decode_args(layer, from, width, height, config, sequence);
        let exe = tool_path("ffmpeg")?;
        let mut child = Command::new(&exe)
            .args(&args)
            // The plan holds the asset path exactly as the IR spells it, so that a
            // plan stays portable between machines and `--plan-only` never depends
            // on a working directory. The root is therefore applied here, where
            // the subprocess actually resolves it — a relative path means "relative
            // to the project", and the project is this directory.
            .current_dir(root)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(ExecError::Io)?;

        let stdout = child
            .stdout
            .take()
            .expect("stdout was piped at spawn; nothing else can take it");
        let stderr = child.stderr.take();
        let backlog = config.backlog.max(1);
        let (tx, rx) = sync_channel::<Vec<u8>>(backlog);
        let frame_bytes = (width as usize) * (height as usize) * 2 * 3;

        // The reader thread is detached on purpose: it holds the only other end
        // of the child's stdout, so joining it would mean `Drop` cannot return
        // while a reader is blocked in `read_exact` on a still-open pipe.
        // Kill-then-forget is the ordering that cannot deadlock.
        thread::Builder::new()
            .name(format!("decode:{}", layer.asset_id))
            .spawn(move || read_frames(stdout, tx, frame_bytes))
            .map_err(ExecError::Io)?;

        let stderr = match stderr {
            Some(mut err) => Some(
                thread::Builder::new()
                    .name(format!("decode-log:{}", layer.asset_id))
                    .spawn(move || {
                        let mut text = String::new();
                        let _ = err.read_to_string(&mut text);
                        text
                    })
                    .map_err(ExecError::Io)?,
            ),
            None => None,
        };

        Ok(Decoder {
            child,
            frames: rx,
            stderr,
            width,
            height,
            frame_bytes,
            next_source: from,
            held: None,
            asset: layer.asset_id.clone(),
            clip: clip.to_string(),
            finished: false,
        })
    }

    /// The source frame the next decoded frame will be.
    pub fn cursor(&self) -> Frame {
        self.next_source
    }

    /// The decoded frame at source frame `target`.
    ///
    /// Source positions never move backwards within a clip — a speed is positive —
    /// so this only skips forward or holds. A backwards request is an error rather
    /// than a silent restart: it means a caller's frame order is wrong, and a
    /// plausible-looking picture would hide that.
    pub fn frame_at(&mut self, target: Frame) -> Result<&RawFrame, ExecError> {
        // The hold case, checked without holding a borrow across the work below.
        if self
            .held
            .as_ref()
            .is_some_and(|(frame, _)| *frame == target)
        {
            let (_, raw) = self.held.as_ref().expect("checked just above");
            return Ok(raw);
        }
        if target < self.next_source {
            return Err(ExecError::BackwardsQuery {
                from: self.next_source.0,
                to: target.0,
            });
        }
        let wanted = (target.0 - self.next_source.0 + 1) as u64;
        let mut last: Vec<u8> = Vec::with_capacity(self.frame_bytes);
        for _ in 0..wanted {
            match self.frames.recv() {
                Ok(bytes) => {
                    last = bytes;
                    self.next_source = Frame(self.next_source.0 + 1);
                }
                Err(_) => {
                    return Err(ExecError::SourceTooShort {
                        asset: self.asset.clone(),
                        clip: self.clip.clone(),
                        wanted: target,
                        got: Frame(self.next_source.0 - 1),
                    });
                }
            }
        }
        let raw = RawFrame::from_bytes(&last, self.width, self.height);
        self.held = Some((target, raw));
        Ok(&self.held.as_ref().expect("just stored").1)
    }

    /// Close the session, reporting a non-zero exit as an error.
    ///
    /// Draining first matters: the subprocess is still writing frames this
    /// compositor will never read, and killing it instead would leave a truncated
    /// source behind a clean exit.
    pub fn finish(mut self) -> Result<(), ExecError> {
        while self.frames.recv().is_ok() {}
        let status = self.child.wait().map_err(ExecError::Io)?;
        self.finished = true;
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

impl Drop for Decoder {
    /// Abandoning a preview must not leave a subprocess decoding a whole film
    /// into a pipe nobody reads.
    ///
    /// Kill before wait: the child is very likely blocked writing to a full pipe,
    /// so a plain `wait` would deadlock against our own reader thread. `kill` does
    /// not care what the child is blocked on.
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn read_frames(mut stdout: ChildStdout, tx: SyncSender<Vec<u8>>, frame_bytes: usize) {
    loop {
        let mut frame = vec![0u8; frame_bytes];
        if stdout.read_exact(&mut frame).is_err() {
            break;
        }
        if tx.send(frame).is_err() {
            // The receiver is gone: the render finished or failed, and nobody is
            // going to read the rest of the asset.
            break;
        }
    }
}

/// The decode command line, spelled once so no caller can omit a colour option.
pub fn decode_args(
    layer: &Layer,
    from: Frame,
    width: u32,
    height: u32,
    config: &DecodeConfig,
    sequence: Option<&SequenceInput>,
) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-hide_banner".into(),
        "-nostats".into(),
        "-loglevel".into(),
        "error".into(),
        // The compositor owns this process's stdin; ffmpeg must not read it.
        "-nostdin".into(),
        "-y".into(),
    ];
    if from.0 > 0 {
        args.push("-ss".into());
        args.push(seek_seconds(from, layer.asset_fps));
    }
    // **Before** the `-i`, because they are options of that input. Placed after
    // it they are read as output options, the image2 demuxer falls back to 25
    // fps, and a declared 24 fps sequence renders at the wrong length with exit
    // code 0. This ordering is the second measured trap in `crate::sequence`,
    // and the first (a hole in the numbering) is refused before we get here.
    if let Some(input) = sequence {
        args.extend(input.input_args());
    }
    args.push("-i".into());
    // The corrected pattern, so a width the files actually have is the width the
    // demuxer is asked for. `%05d` against files named `frame_1` matches nothing
    // and renders empty, which is the third measured trap.
    args.push(match sequence {
        Some(input) => input.pattern.display().to_string(),
        None => layer.asset_path.clone(),
    });
    args.push("-an".into());
    args.push("-sn".into());
    args.push("-vf".into());
    args.push(scale_filter(layer, width, height, config));
    args.push("-pix_fmt".into());
    args.push(PIX_FMT.into());
    args.push("-f".into());
    args.push("rawvideo".into());
    args.push("pipe:1".into());
    args
}

/// The `scale` filter with every colour decision named.
///
/// `auto` is used for none of them. The six options are the ones `ffmpeg -h
/// filter=scale` exposes; each has a default that guesses, and each guess is
/// invisible in the output.
pub fn scale_filter(layer: &Layer, width: u32, height: u32, config: &DecodeConfig) -> String {
    let colour = layer.colour;
    let shrinking = width < layer.source_size.0 || height < layer.source_size.1;
    let flags = if shrinking {
        &config.flags_down
    } else {
        &config.flags_up
    };
    format!(
        "scale=w={width}:h={height}:\
         in_range={in_range}:out_range={in_range}:\
         in_color_matrix={matrix}:out_color_matrix={matrix}:\
         in_h_chr_pos={h_pos}:in_v_chr_pos={v_pos}:\
         flags={flags},format={pix_fmt}",
        in_range = range_name(colour.range),
        matrix = matrix_name(colour.matrix),
        h_pos = (chroma_siting(colour.siting).offset() * 256.0).round() as i32,
        v_pos = 128,
        pix_fmt = PIX_FMT,
    )
}

/// A source frame as a seek position.
///
/// Six decimals: a microsecond, some forty thousand times finer than a frame at
/// any rate this accepts. Computed from the asset's exact rational rate rather
/// than from a float seconds count, so the seek lands on the same frame for a
/// 23.976 asset as for a 25 one.
pub fn seek_seconds(frame: Frame, asset_fps: film_ir::Fps) -> String {
    let seconds = frame.0 as f64 * asset_fps.den as f64 / asset_fps.num as f64;
    format!("{seconds:.6}")
}

/// The tail of a tool's log, where the reason usually is.
pub fn tail(text: &str) -> String {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(25)..].join("\n")
}
