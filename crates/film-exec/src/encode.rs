//! FFmpeg as a codec: pipe finished frames out, bit-exactly.
//!
//! # What ffmpeg is asked for here
//!
//! A codec, not a compositor. The pixel format on the wire in is full chroma —
//! `yuv444p16le`, the same one [`crate::decode`] produces — and the arithmetic
//! that got there was done by film-lang, in `crate::colour`. What is left
//! for ffmpeg is the thing it is good at: a chroma-plane reduction and a
//! container.
//!
//! # The write boundary names every colour decision too
//!
//! `rgb -> yuv` is a matrix and a range like any other, and `scale` would guess at
//! both if allowed: `in_color_matrix` defaults to `auto`, which resolves to
//! BT.601 for RGB input, and `out_range` defaults to `auto` too. So the chain
//! names both explicitly. Because the input is already full chroma, the only
//! conversion left is the 4:4:4 to 4:2:0 reduction, done with `area` (a box
//! average) rather than the default bicubic, which would ring on a hard edge.
//!
//! # Bit-exactness (SPEC C3)
//!
//! Without `-fflags +bitexact -flags:v +bitexact -map_metadata -1`, two renders of
//! one IR differ: the container records a creation time and encoders stamp a
//! version string into the stream. Same input, same machine, different bytes, and
//! a gate comparing hashes reports a failure that is not a picture problem.
//! `tests/range_identity.rs` renders the same film twice and compares the files,
//! so this is pinned rather than intended.
//!
//! # The write boundary is banded like the rest of the frame
//!
//! `rgb -> yuv` is three more `powf` calls a pixel on top of the matrix and the
//! range, and it used to be the largest sequential thing left in delivery —
//! 15.3 ms of a 17.0 ms frame at 640x360, measured. It is independent by row in
//! exactly the way compositing is, so it is split by row on the same
//! [`Threads`] and the same [`parallel::map_bands`], one band per
//! [`parallel::MIN_ROWS_PER_BAND`] rows at a minimum. Same arithmetic, same
//! order, same bytes; `tests/threads.rs` compares them at one worker and at
//! twelve, element by element on the bytes and again on the encoded file.
//!
//! The one thing banding does not do is make the `powf` cheaper. See the
//! transfer-function call in [`append_yuv444p16`].
//!
//! # What it was worth
//!
//! 640x360, 120 frames, the one-worker arm re-measured beside every row and the
//! minimum of three trials, the two builds alternating in one window so the
//! ratio means something on a machine with desktop contention:
//!
//! | delivery, ms/frame | before | after |
//! |---|---|---|
//! | 1 worker | 25.60 | 25.78 |
//! | 20 workers | 18.80 | 5.71 |
//!
//! The one-worker arms agree, which is the point: the same arithmetic, the same
//! bytes, and the wall clock moved only where the split is. **What is left
//! sequential in a delivery frame** is the decode subprocess, the pipe to ffmpeg,
//! the two scope joins a composite costs per layer per frame, the caption
//! overlay, and the frame loop itself. The write boundary is no longer on that
//! list.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};

use film_ir::Fps;

use crate::colour::{Range as CodeRange, Rgb, YuvMatrix};
use crate::parallel::{self, Threads};
use crate::plan::{ColourMatrix, ColourRange};
use crate::{Canvas, ExecError, tool_path};

/// The pixel format frames are handed to the encoder in. Full chroma, 16-bit.
pub const PIX_FMT: &str = "yuv444p16le";

/// How an output file is encoded.
#[derive(Debug, Clone, PartialEq)]
pub struct EncodeSpec {
    pub width: u32,
    pub height: u32,
    pub fps: Fps,
    /// A specific encoder (`libx264`, `h264_nvenc`), or `None` to let ffmpeg
    /// choose from the codec family.
    pub encoder: Option<String>,
    pub video_codec: String,
    pub crf: u32,
    pub container: String,
    /// The colour of the *output*, which is a decision about the deliverable
    /// rather than about any source.
    pub matrix: ColourMatrix,
    pub range: ColourRange,
    /// A finished mixdown to mux alongside the picture, or `None` for a file
    /// with no audio stream.
    ///
    /// **A file, not a second pipe.** SPEC C16 is about where the *arithmetic*
    /// happens, and it happens in `crate::audio` before ffmpeg is started; what
    /// is left here is a mux. `std::process` cannot hand a child an arbitrary
    /// file descriptor on Windows, so a second pipe would mean a temp file
    /// anyway — with less code and an honest name.
    pub audio: Option<AudioInput>,
    /// The audio codec the deliverable asks for, or `None` to take the one the
    /// container can hold.
    ///
    /// The document decides (SPEC C2). `None` is the fallback for a caller that
    /// has no document in hand, and the fallback is a *post-encode* failure if it
    /// is ever wrong: ffmpeg accepts `aac` into an `mp4` and refuses it into a
    /// `mkv` with a container-support error, which is a confusing way to learn a
    /// codec list.
    pub audio_codec: Option<String>,
    pub audio_bitrate: String,
}

/// A mixdown, finished, waiting to be muxed.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioInput {
    pub path: PathBuf,
    pub format: crate::audio::AudioFormat,
    pub codec: String,
    pub bitrate: String,
}

impl AudioInput {
    /// A mixdown with the codec and bitrate the deliverable asked for.
    pub fn new(
        path: PathBuf,
        format: crate::audio::AudioFormat,
        codec: String,
        bitrate: String,
    ) -> AudioInput {
        AudioInput {
            path,
            format,
            codec,
            bitrate,
        }
    }
}

impl EncodeSpec {
    /// Full-range BT.709, the natural default for an RGB-derived deliverable.
    pub fn new(width: u32, height: u32, fps: Fps) -> EncodeSpec {
        EncodeSpec {
            width,
            height,
            fps,
            encoder: None,
            video_codec: "libx264".to_string(),
            crf: 18,
            container: "mp4".to_string(),
            matrix: ColourMatrix::Bt709,
            range: ColourRange::Full,
            audio: None,
            audio_codec: None,
            audio_bitrate: "192k".to_string(),
        }
    }

    pub fn output_matrix(&self) -> YuvMatrix {
        match self.matrix {
            ColourMatrix::Bt601 => YuvMatrix::Bt601,
            ColourMatrix::Bt709 => YuvMatrix::Bt709,
        }
    }

    pub fn output_range(&self) -> CodeRange {
        match self.range {
            ColourRange::Limited => CodeRange::Limited,
            ColourRange::Full => CodeRange::Full,
        }
    }
}

/// A live encode session: one ffmpeg subprocess reading frames from a pipe.
#[derive(Debug)]
pub struct Encoder {
    child: Child,
    stdin: Option<ChildStdin>,
    spec: EncodeSpec,
    /// How many workers write frames into the pipe. See [`crate::parallel`].
    threads: Threads,
    /// Reused between frames, so encoding does not allocate per frame.
    scratch: Vec<u8>,
    written: u64,
}

impl Encoder {
    /// Start encoding into `out`.
    ///
    /// `-an` is used only when the spec names no mixdown. With one, the audio is
    /// a second, already-finished input and is muxed rather than filtered —
    /// which is C16's whole sentence: the arithmetic is already done, so there
    /// is nothing left for ffmpeg to decide.
    pub fn open(out: &Path, spec: &EncodeSpec) -> Result<Encoder, ExecError> {
        let args = encode_args(out, spec);
        let exe = tool_path("ffmpeg")?;
        let mut child = Command::new(&exe)
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            // Inherited: ffmpeg's diagnostics go to the operator's terminal, and
            // capturing them here would mean a second pipe that only ever fills.
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(ExecError::Io)?;
        let stdin = child.stdin.take();
        let frame_bytes = (spec.width as usize) * (spec.height as usize) * 2 * 3;
        Ok(Encoder {
            child,
            stdin,
            spec: spec.clone(),
            threads: Threads::default(),
            scratch: Vec::with_capacity(frame_bytes),
            written: 0,
        })
    }

    /// How many frames have been written.
    pub fn frames_written(&self) -> u64 {
        self.written
    }

    /// Write frames on `threads` workers.
    ///
    /// The default is whatever this machine can run at once, and
    /// [`Threads::one`] is the sequential path: the same arithmetic, the same
    /// bytes, no thread. **The bytes do not depend on this**, for the same
    /// reason the composited canvas does not — see [`crate::parallel`]. So this
    /// is a throughput knob and not a rendering mode, which is why the worker
    /// count lives beside the scratch buffer rather than in [`EncodeSpec`]:
    /// nothing about the deliverable changes with it.
    pub fn with_threads(mut self, threads: Threads) -> Encoder {
        self.threads = threads;
        self
    }

    /// The worker count this encoder writes frames on.
    pub fn threads(&self) -> Threads {
        self.threads
    }

    /// Append one composited frame.
    pub fn write(&mut self, canvas: &Canvas) -> Result<(), ExecError> {
        // Straight into `scratch`, which is already sized for one frame. A
        // conversion that handed back its own buffer would allocate six bytes a
        // pixel per frame and then copy all of them once more to get here.
        self.scratch.clear();
        append_yuv444p16(canvas, &self.spec, &mut self.scratch, self.threads);
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| ExecError::Io(std::io::Error::other("the encoder's stdin is closed")))?;
        stdin.write_all(&self.scratch).map_err(ExecError::Io)?;
        self.written += 1;
        Ok(())
    }

    /// Close the pipe, wait for the muxer, and report a non-zero exit.
    pub fn finish(mut self) -> Result<(), ExecError> {
        drop(self.stdin.take());
        let status = self.child.wait().map_err(ExecError::Io)?;
        if !status.success() {
            return Err(ExecError::ToolFailed {
                tool: "ffmpeg".to_string(),
                code: status.code().unwrap_or(-1),
                stderr: "see the ffmpeg output above".to_string(),
            });
        }
        Ok(())
    }
}

/// A composited frame as full-chroma 16-bit YUV, the encoder's input format.
///
/// Three steps in this order, and the order is the whole point: the working space
/// is **encoded back** to the signal domain (BT.709's Y'CbCr is defined on
/// gamma-encoded R'G'B', not on linear light), then the matrix, then the range.
/// All three come from the functions `crate::colour` already pins.
///
/// `threads` splits the frame into row bands; the bytes are the same at any
/// count, and [`crate::parallel`] is why that is an equality rather than a
/// tolerance.
pub fn to_yuv444p16(canvas: &Canvas, spec: &EncodeSpec, threads: Threads) -> Vec<u8> {
    let mut out = Vec::with_capacity(canvas.pixels() * 6);
    append_yuv444p16(canvas, spec, &mut out, threads);
    out
}

/// Append one composited frame to `out`, in [`to_yuv444p16`]'s format.
///
/// The buffer belongs to the caller so that converting a frame does not
/// allocate: one frame is six bytes a pixel, so a conversion that returned a
/// fresh buffer costs an allocation **and** a full copy into the caller's on
/// every frame of the film. The arithmetic per pixel is the same three steps in
/// the same order as the function above, and writes the same bytes; only the
/// destination and the way the index is reached differ.
///
/// Nothing here reads `out`'s existing length except to append after it, so a
/// caller may reuse one buffer for a whole film.
///
/// # Where the split lands
///
/// **At the write boundary, by row, on the same [`Threads`] and the same
/// [`parallel::map_bands`] the compositor already uses.** A row of this function
/// reads that row's three working samples and writes that row's three plane
/// samples: no row reads another row, nothing is accumulated across rows, and no
/// two rows write the same byte. So a worker handed rows `a..b` runs exactly the
/// arithmetic the sequential loop runs for those rows — a parallel frame is a set
/// of disjoint sequential frames, which is what makes the equality a test rather
/// than a hope.
///
/// Not across frames, and not per frame per plane: the decoders are sequenced
/// subprocesses, so pulling several frames at once would spend the O(1) memory
/// contract of SPEC §2.1 to buy wall clock. One frame in flight, one band split,
/// and a worker is a slice of the caller's own buffer — so twenty of them are
/// twenty slices and not twenty frames.
///
/// A frame shorter than [`parallel::MIN_ROWS_PER_BAND`] gets one band and no
/// thread at all, which is the same sequential line the compositor draws at and
/// for the same reason: thread setup is tens of microseconds against a row that
/// is tens of microseconds of real arithmetic. At `Threads::one()` this function
/// is the sequential loop, over a longer list, running the same code.
/// # Why the plane loop indexes `[u8; 2]`
///
/// The three `as_chunks_mut` calls below are `slice::as_chunks_mut`, stable since
/// 1.88 against this crate's declared MSRV of 1.85 — which `clippy`'s
/// `incompatible_msrv` reports three times, and which is left standing rather
/// than allowed: on this toolchain an `#[allow]` for that lint makes the pass fail
/// with a spurious `unstable library feature str_as_str` error, and silencing a
/// lint that way would be a worse trade than three warnings. Indexing as
/// `[u8; 2]` rather than as a `&mut [u8]` of length two makes each plane sample
/// one store of a whole sample instead of a `copy_from_slice` whose length the
/// optimiser cannot see without checking it. The rewrite that would respect the
/// declared MSRV gives the optimiser back exactly that length check, so the MSRV
/// is what has to move — a policy decision, not a lint fix.
fn append_yuv444p16(canvas: &Canvas, spec: &EncodeSpec, out: &mut Vec<u8>, threads: Threads) {
    let matrix = spec.output_matrix();
    let range = spec.output_range();
    let working = canvas.working.as_colour();
    let width = canvas.width;
    let count = canvas.pixels();
    let start = out.len();
    out.resize(start + count * 6, 0);
    let (luma, chroma) = out[start..].split_at_mut(count * 2);
    let (cb_plane, cr_plane) = chroma.split_at_mut(count * 2);
    // The bands are cut once, here, and are the same cut the compositor makes:
    // rows, never thinner than `MIN_ROWS_PER_BAND`, contiguous so that a worker
    // walks its own rows once. The plane sizing and the split are not per-row
    // decisions, so they are not inside the band.
    let rows = threads.rows(canvas.height);
    // Two bytes a sample in a plane, three samples interleaved in the canvas, so
    // a plane's row is `width * 2` and the canvas's is `width * 3`. The three
    // splits differ by exactly that factor and by nothing else.
    let bands = parallel::split_rows(luma, &rows, width * 2)
        .into_iter()
        .zip(parallel::split_rows(cb_plane, &rows, width * 2))
        .zip(parallel::split_rows(cr_plane, &rows, width * 2))
        .zip(rows.iter().cloned())
        .collect::<Vec<_>>();
    parallel::map_bands(bands, |(((luma, cb_plane), cr_plane), rows)| {
        // The canvas is read by every band and written by none, so a band takes
        // the rows it was given rather than being handed a slice of them: the
        // read side has nothing that needs to be exclusive, and sharing a slice
        // would mean a lock for no reason.
        let stride = width as usize * 3;
        let first = rows.start as usize * stride;
        let rgb = &canvas.rgb[first..first + rows.len() * stride];
        let (luma, _) = luma.as_chunks_mut::<2>();
        let (cb_plane, _) = cb_plane.as_chunks_mut::<2>();
        let (cr_plane, _) = cr_plane.as_chunks_mut::<2>();
        for (((luma_pair, cb_pair), cr_pair), rgb) in luma
            .iter_mut()
            .zip(cb_plane.iter_mut())
            .zip(cr_plane.iter_mut())
            .zip(rgb.chunks_exact(3))
        {
            let yuv = matrix.rgb_to_yuv(Rgb {
                // **The cost that must remain.** Three `powf` calls a pixel, on
                // the way out of the working space and into the signal domain
                // the matrix is defined on. Banding spreads this cost across
                // workers; it does not remove it, and nothing here may. A lookup
                // table, `exp2`/`log2` against a fitted exponent, a vectorised
                // `powf`, or a default that made the working space linear would
                // each change output pixels — and C3 makes a document's output
                // reproducible down to *which* pixels they are, not merely to how
                // close they are. It looks like the obvious next win. It is not
                // permitted, and the reason is C3, not the arithmetic.
                r: working.encode(rgb[0]),
                g: working.encode(rgb[1]),
                b: working.encode(rgb[2]),
            });
            *luma_pair = code16(range.encode_luma(yuv.y));
            *cb_pair = code16(range.encode_chroma(yuv.cb));
            *cr_pair = code16(range.encode_chroma(yuv.cr));
        }
    });
}

/// An 8-bit code widened to a 16-bit plane sample.
///
/// Multiplied by 257, so full swing lands on `0x0000` and `0xFFFF` exactly, and
/// the decoder's `>> 8` is the matching narrowing. The two compose to the identity
/// on an 8-bit source.
fn code16(code: u8) -> [u8; 2] {
    ((code as u16) * 257).to_le_bytes()
}

/// The encode command line, spelled once so no caller can omit a bit-exact flag.
pub fn encode_args(out: &Path, spec: &EncodeSpec) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-hide_banner".into(),
        "-nostats".into(),
        "-loglevel".into(),
        "error".into(),
        "-y".into(),
    ];
    // Input 0 is the video pipe, always, so the `-map` below never has to know
    // whether a mixdown exists. The audio, when there is one, is input 1.
    args.extend([
        "-f".into(),
        "rawvideo".into(),
        "-pix_fmt".into(),
        PIX_FMT.into(),
        "-s".into(),
        format!("{}x{}", spec.width, spec.height),
        "-framerate".into(),
        spec.fps.to_string(),
        "-i".into(),
        "pipe:0".into(),
    ]);
    if let Some(audio) = &spec.audio {
        // The second input's format is named rather than inferred, for the same
        // reason the decode boundary names the matrix: a demuxer told nothing
        // picks a rate, and a mixdown read at the wrong rate is wrong in a way
        // no gate reports.
        args.extend([
            "-f".into(),
            "f32le".into(),
            "-ar".into(),
            audio.format.sample_rate.to_string(),
            "-ac".into(),
            audio.format.ac_argument(),
            "-i".into(),
            audio.path.display().to_string(),
        ]);
    }
    match &spec.audio {
        // Explicit, because with two inputs ffmpeg's own stream selection
        // would pick the "best" video stream and could take the audio from the
        // wrong input.
        Some(_) => {
            args.push("-map".into());
            args.push("0:v:0".into());
            args.push("-map".into());
            args.push("1:a:0".into());
        }
        None => {
            args.push("-an".into());
        }
    }
    args.push("-vf".into());
    args.push(output_filter(spec));
    match &spec.encoder {
        Some(enc) => {
            args.push("-c:v".into());
            args.push(enc.clone());
        }
        None => {
            args.push("-c:v".into());
            args.push(spec.video_codec.clone());
        }
    }
    args.push("-crf".into());
    args.push(spec.crf.to_string());
    args.push("-r".into());
    args.push(spec.fps.to_string());
    if let Some(audio) = &spec.audio {
        args.push("-c:a".into());
        args.push(audio.codec.clone());
        args.push("-b:a".into());
        args.push(audio.bitrate.clone());
    }
    // Bit-exact (SPEC C3): no creation time, no encoder tag.
    args.push("-fflags".into());
    args.push("+bitexact".into());
    args.push("-flags:v".into());
    args.push("+bitexact".into());
    if spec.audio.is_some() {
        args.push("-flags:a".into());
        args.push("+bitexact".into());
    }
    args.push("-map_metadata".into());
    args.push("-1".into());
    args.push(out.display().to_string());
    args
}

/// The 4:4:4 to 4:2:0 reduction, with the output's colour named.
pub fn output_filter(spec: &EncodeSpec) -> String {
    let range = match spec.range {
        ColourRange::Limited => "tv",
        ColourRange::Full => "pc",
    };
    let matrix = match spec.matrix {
        ColourMatrix::Bt601 => "smpte170m",
        ColourMatrix::Bt709 => "bt709",
    };
    format!(
        "scale=in_range={range}:out_range={range}:\
         in_color_matrix={matrix}:out_color_matrix={matrix}:\
         in_h_chr_pos=128:in_v_chr_pos=128:flags=area,format=yuv420p"
    )
}

/// The container suffix for a caller that has to build a path.
pub fn output_suffix(spec: &EncodeSpec) -> String {
    if spec.container.is_empty() {
        String::new()
    } else {
        format!(".{}", spec.container)
    }
}
