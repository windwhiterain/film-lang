//! FFmpeg as an audio codec: samples in, samples out.
//!
//! C16 moves the whole audio graph into film-lang, and what is left for ffmpeg
//! is a demuxer on one side and a muxer on the other. Neither direction builds a
//! filter, and neither decides anything.
//!
//! # The wire format is `f32le`, and it is ffmpeg's choice not ours
//!
//! There is no 64-bit float PCM in every ffmpeg build, so the pipe carries
//! `f32le` and [`Samples::from_f32le`] widens it on arrival. `f32` rather than
//! `s16le` on purpose: a 16-bit pipe would quantise *before* the mix, which is
//! the defect C16 exists to remove — the sum of nineteen beds would accumulate
//! nineteen quantisation errors per sample, and those errors are not signal.
//! Widening `f32` to `f64` is exact, so the domain every later operation happens
//! in is genuinely the one the arithmetic was written for.
//!
//! # Every conversion is named
//!
//! `-ar` and `-ac` are both spelled, on both sides. ffmpeg's defaults for them
//! are not "whatever the input was" — the demuxer resamples to a default rate if
//! the caller does not name one, and a caller that does not name `-ac` gets a
//! downmix. Both would change the *number* silently, and a loudness measurement
//! taken at the wrong rate is wrong in a way no gate reports. The same rule the
//! decode boundary follows for colour: name the decision, or do not claim it.
//!
//! # Trim is arithmetic, not a filter
//!
//! [`decode_range`] is this module's `atrim`: a clip's source range becomes a
//! seek and a duration in seconds, and *the sample count that results is measured
//! by ffmpeg, not predicted by film-lang*. The alternative — asking film-exec to
//! compute how many samples a second-range contains and truncating the pipe
//! itself — is a second clock, and it is the one SPEC §8 records as a fixed
//! defect (`Speed::mean()` being a trapezoidal estimate, so every speed-ramped
//! clip's length was approximate). ffmpeg's demuxer already knows where the
//! frames are; asking it is cheaper than disagreeing with it.
//!
//! What film-lang does own is the *placement*: [`crate::audio::mix::mix`] places
//! the returned block on the timeline by sample index, and
//! [`crate::audio::Samples::frames`] is the length it actually got.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use crate::audio::{AudioFormat, Samples};
use crate::{ExecError, tool_path};

/// Decode a whole file's audio to samples.
pub fn decode(path: &Path, format: AudioFormat) -> Result<Samples, ExecError> {
    let args = decode_args(path, None, format);
    let bytes = run_capture("ffmpeg", &args)?;
    Ok(Samples::from_f32le(&bytes, format))
}

/// Decode only the part of a file a clip uses, by seconds.
///
/// The clip's `src_in` and `src_out` arrive as seconds because that is the only
/// unit an ffmpeg seek accepts; the conversion from frames to seconds is
/// [`film_ir::Fps::frames_to_seconds`] and happens in the caller.
pub fn decode_range(
    path: &Path,
    from_secs: f64,
    to_secs: Option<f64>,
    format: AudioFormat,
) -> Result<Samples, ExecError> {
    if !(from_secs.is_finite() && from_secs >= 0.0) {
        return Err(ExecError::BadAudioRange { from_secs, to_secs });
    }
    if let Some(to) = to_secs {
        if !(to.is_finite() && to >= from_secs) {
            return Err(ExecError::BadAudioRange { from_secs, to_secs });
        }
    }
    let args = decode_args(path, Some((from_secs, to_secs)), format);
    let bytes = run_capture("ffmpeg", &args)?;
    Ok(Samples::from_f32le(&bytes, format))
}

/// The decode command line, spelled in one place so no caller can drop a flag.
pub fn decode_args(
    path: &Path,
    range: Option<(f64, Option<f64>)>,
    format: AudioFormat,
) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-hide_banner".into(),
        "-nostats".into(),
        "-loglevel".into(),
        "error".into(),
    ];
    if let Some((from, _)) = range {
        // `-ss` before `-i` seeks by keyframe and is fast; a render reads a
        // clip's in-point out of the middle of long assets, so this is the
        // difference between a two-second read and a two-minute one.
        args.push("-ss".into());
        args.push(format!("{from:.6}"));
    }
    args.push("-i".into());
    args.push(path.display().to_string());
    args.push("-vn".into());
    if let Some((from, Some(to))) = range {
        // `-t` is a **duration from the seek point**, not an end point, and
        // passing an end point there silently returns a clip that is too long by
        // exactly `from` seconds. Subtracting here rather than asking the caller
        // for a duration is the point: the IR speaks in `src_in` / `src_out`,
        // a *range*, and a caller holding a range should not have to know that
        // ffmpeg wants the difference.
        args.push("-t".into());
        args.push(format!("{:.6}", to - from));
    }
    // Named on the way out, every one of them.
    args.push("-f".into());
    args.push("f32le".into());
    args.push("-acodec".into());
    args.push("pcm_f32le".into());
    args.push("-ar".into());
    args.push(format.sample_rate.to_string());
    args.push("-ac".into());
    args.push(format.ac_argument());
    args.push("pipe:1".into());
    args
}

/// Write samples to a file, as ffmpeg's codec.
///
/// `audio_codec` is a codec name (`aac`, `pcm_s16le`), and the container is
/// whatever the caller named in the path. **The same bit-exact flags as the
/// video encoder**: without them a container records a creation time and an
/// encoder stamps a version string into the stream, so two renders of one IR
/// produce different bytes and a gate comparing hashes reports a failure that is
/// not a picture problem (SPEC C3).
pub fn encode(samples: &Samples, out: &Path, audio_codec: &str) -> Result<(), ExecError> {
    let args = encode_args(out, samples.format(), audio_codec);
    let exe = tool_path("ffmpeg")?;
    let mut child = Command::new(&exe)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(ExecError::Io)?;
    {
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| ExecError::Io(std::io::Error::other("ffmpeg stdin is closed")))?;
        stdin
            .write_all(&samples.to_f32le())
            .map_err(ExecError::Io)?;
    }
    let out = child.wait_with_output().map_err(ExecError::Io)?;
    if !out.status.success() {
        return Err(ExecError::ToolFailed {
            tool: "ffmpeg".to_string(),
            code: out.status.code().unwrap_or(-1),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        });
    }
    Ok(())
}

/// The encode command line, spelled once so no caller can omit a bit-exact flag.
pub fn encode_args(out: &Path, format: AudioFormat, audio_codec: &str) -> Vec<String> {
    vec![
        "-hide_banner".into(),
        "-nostats".into(),
        "-loglevel".into(),
        "error".into(),
        "-y".into(),
        "-f".into(),
        "f32le".into(),
        "-ar".into(),
        format.sample_rate.to_string(),
        "-ac".into(),
        format.ac_argument(),
        "-i".into(),
        "pipe:0".into(),
        "-c:a".into(),
        audio_codec.to_string(),
        // Bit-exact (SPEC C3). See the module docs.
        "-fflags".into(),
        "+bitexact".into(),
        "-flags:a".into(),
        "+bitexact".into(),
        "-map_metadata".into(),
        "-1".into(),
        out.display().to_string(),
    ]
}

/// Write samples as a **raw, unencoded** block for a later mux.
///
/// **No lossy codec, on purpose.** The mixdown's whole point (SPEC C16) is that
/// every audio decision is made on `f64` samples before anything compresses
/// them, so the stage between the mix and the muxer must not re-encode: a round
/// trip through AAC here and then through the output codec again would quantise
/// the sum twice, and the loudness the gate measures would be the loudness of
/// two lossy passes rather than of the mix. `f32le` in a `.f32le` file is a
/// container ffmpeg reads directly as the second input of the real encode.
///
/// `pcm_f32le` is the codec *name* for `f32le`; naming it explicitly is what
/// keeps the file from being probed as something else.
pub fn encode_raw(samples: &Samples, out: &Path, format: AudioFormat) -> Result<(), ExecError> {
    let args = vec![
        "-hide_banner".into(),
        "-nostats".into(),
        "-loglevel".into(),
        "error".into(),
        "-y".into(),
        "-f".into(),
        "f32le".into(),
        "-ar".into(),
        format.sample_rate.to_string(),
        "-ac".into(),
        format.ac_argument(),
        "-i".into(),
        "pipe:0".into(),
        "-c:a".into(),
        "pcm_f32le".into(),
        // **Named on the way out too.** ffmpeg picks an output muxer from the
        // filename extension, and it has no muxer registered for `.f32le`; told
        // nothing it exits with "Unable to choose an output format for ...". A
        // `mixdown.f32le` that does not exist is then a `BrokenPipe` on the
        // *video* pipe several steps later, which names neither the file nor
        // the reason.
        "-f".into(),
        "f32le".into(),
        out.display().to_string(),
    ];
    let exe = tool_path("ffmpeg")?;
    let mut child = Command::new(&exe)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(ExecError::Io)?;
    {
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| ExecError::Io(std::io::Error::other("ffmpeg stdin is closed")))?;
        stdin
            .write_all(&samples.to_f32le())
            .map_err(ExecError::Io)?;
    }
    let out = child.wait_with_output().map_err(ExecError::Io)?;
    if !out.status.success() {
        return Err(ExecError::ToolFailed {
            tool: "ffmpeg".to_string(),
            code: out.status.code().unwrap_or(-1),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        });
    }
    Ok(())
}

fn run_capture(tool: &str, args: &[String]) -> Result<Vec<u8>, ExecError> {
    let exe = tool_path(tool)?;
    let mut child = Command::new(&exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(ExecError::Io)?;
    let mut bytes = Vec::new();
    if let Some(mut stdout) = child.stdout.take() {
        stdout.read_to_end(&mut bytes).map_err(ExecError::Io)?;
    }
    let status = child.wait().map_err(ExecError::Io)?;
    if !status.success() {
        let mut stderr = String::new();
        if let Some(mut e) = child.stderr.take() {
            let _ = e.read_to_string(&mut stderr);
        }
        return Err(ExecError::ToolFailed {
            tool: tool.to_string(),
            code: status.code().unwrap_or(-1),
            stderr: stderr.trim().to_string(),
        });
    }
    Ok(bytes)
}
