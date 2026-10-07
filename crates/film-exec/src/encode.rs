//! FFmpeg as a codec: pipe finished frames out, bit-exactly.
//!
//! # What ffmpeg is asked for here
//!
//! A codec, not a compositor. The pixel format on the wire in is full chroma —
//! `yuv444p16le`, the same one [`crate::decode`] produces — and the arithmetic
//! that got there was done by film-lang, in `film_render::colour`. What is left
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

use std::io::Write;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};

use film_ir::Fps;
use film_render::colour::{Range as CodeRange, Rgb, YuvMatrix};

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
    /// Reused between frames, so encoding does not allocate per frame.
    scratch: Vec<u8>,
    written: u64,
}

impl Encoder {
    /// Start encoding into `out`.
    ///
    /// Phase 2 is video-only and `-an` is unconditional: there is no audio to lose
    /// yet, and the file carries no audio stream. `Plan::notes` says so out loud so
    /// nobody has to discover it by probing the output.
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
            scratch: Vec::with_capacity(frame_bytes),
            written: 0,
        })
    }

    /// How many frames have been written.
    pub fn frames_written(&self) -> u64 {
        self.written
    }

    /// Append one composited frame.
    pub fn write(&mut self, canvas: &Canvas) -> Result<(), ExecError> {
        self.scratch.clear();
        self.scratch
            .extend_from_slice(&to_yuv444p16(canvas, &self.spec));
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
/// All three come from the functions `film_render::colour` already pins.
pub fn to_yuv444p16(canvas: &Canvas, spec: &EncodeSpec) -> Vec<u8> {
    let matrix = spec.output_matrix();
    let range = spec.output_range();
    let working = canvas.working.as_colour();
    let count = canvas.pixels();
    let mut luma = Vec::with_capacity(count * 2);
    let mut cb_plane = Vec::with_capacity(count * 2);
    let mut cr_plane = Vec::with_capacity(count * 2);
    for i in 0..count {
        let yuv = matrix.rgb_to_yuv(Rgb {
            r: working.encode(canvas.rgb[i * 3]),
            g: working.encode(canvas.rgb[i * 3 + 1]),
            b: working.encode(canvas.rgb[i * 3 + 2]),
        });
        luma.extend_from_slice(&code16(range.encode_luma(yuv.y)));
        cb_plane.extend_from_slice(&code16(range.encode_chroma(yuv.cb)));
        cr_plane.extend_from_slice(&code16(range.encode_chroma(yuv.cr)));
    }
    luma.extend_from_slice(&cb_plane);
    luma.extend_from_slice(&cr_plane);
    luma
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
        "-an".into(),
        "-vf".into(),
        output_filter(spec),
    ];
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
    // Bit-exact (SPEC C3): no creation time, no encoder tag.
    args.push("-fflags".into());
    args.push("+bitexact".into());
    args.push("-flags:v".into());
    args.push("+bitexact".into());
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
