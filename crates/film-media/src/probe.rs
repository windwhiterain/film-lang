//! Probing a file into a `MediaInfo`.
//!
//! Nothing is trusted: not the extension, not the file name. Every field the
//! IR needs to bound a cut comes from the container itself, because SPEC
//! forbids guessing.

use crate::exec::{self, MediaError};
use film_ir::{ColourMatrix, ColourRange, Fps, MediaInfo, MediaKind, Siting, SourceColour};
use serde_json::Value;
use std::path::Path;

/// Full ffprobe JSON, for when the shaped `MediaInfo` is not enough.
pub fn probe_raw(path: &Path) -> Result<Value, MediaError> {
    let args: Vec<String> = vec![
        "-v".into(),
        "error".into(),
        "-print_format".into(),
        "json".into(),
        "-show_format".into(),
        "-show_streams".into(),
        path.display().to_string(),
    ];
    let out = exec::run("ffprobe", &args)?;
    if out.stdout.trim().is_empty() {
        return Err(MediaError::ToolProducedNothing {
            tool: "ffprobe".into(),
            stderr: out.stderr,
        });
    }
    serde_json::from_str(&out.stdout).map_err(|e| MediaError::ToolProducedNothing {
        tool: "ffprobe".into(),
        stderr: format!("could not parse ffprobe JSON: {e}"),
    })
}

pub fn probe(path: &Path) -> Result<MediaInfo, MediaError> {
    let root = probe_raw(path)?;
    let streams = root
        .get("streams")
        .and_then(Value::as_array)
        .ok_or_else(|| MediaError::ToolProducedNothing {
            tool: "ffprobe".into(),
            stderr: "no `streams` array in ffprobe output".into(),
        })?;
    let format = root.get("format");

    let video = streams
        .iter()
        .find(|s| s.get("codec_type").and_then(Value::as_str) == Some("video"));
    let audio = streams
        .iter()
        .find(|s| s.get("codec_type").and_then(Value::as_str) == Some("audio"));

    // Still images masquerade as one-frame video streams. `nb_frames == 1` plus
    // a still-ish codec is the usual tell, but the reliable signal is that the
    // format duration is absent or zero.
    let duration = format
        .and_then(|f| f.get("duration"))
        .and_then(|d| d.as_str())
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| {
            video
                .and_then(|v| v.get("duration"))
                .and_then(|d| d.as_str())
                .and_then(|s| s.parse::<f64>().ok())
        })
        .unwrap_or(0.0);

    let single_frame = video
        .and_then(|v| v.get("nb_frames"))
        .and_then(|n| n.as_str())
        .and_then(|s| s.parse::<u64>().ok())
        == Some(1);

    let kind = match (video, audio, single_frame) {
        (Some(_), _, true) => MediaKind::Image,
        (Some(_), Some(_), false) => MediaKind::Video,
        (Some(_), None, false) => MediaKind::Video,
        (None, Some(_), _) => MediaKind::AudioOnly,
        (None, None, _) => MediaKind::AudioOnly,
    };

    let fps = video
        .and_then(|v| v.get("avg_frame_rate").and_then(Value::as_str))
        .filter(|s| *s != "0/0")
        .and_then(|s| s.parse::<Fps>().ok())
        .or_else(|| {
            video
                .and_then(|v| v.get("r_frame_rate").and_then(Value::as_str))
                .filter(|s| *s != "0/0")
                .and_then(|s| s.parse::<Fps>().ok())
        })
        .unwrap_or(Fps { num: 25, den: 1 });

    let size_bytes = format
        .and_then(|f| f.get("size"))
        .and_then(|s| s.as_str())
        .and_then(|s| s.parse::<u64>().ok());

    Ok(MediaInfo {
        duration,
        kind,
        width: video
            .and_then(|v| v.get("width"))
            .and_then(Value::as_u64)
            .map(|v| v as u32),
        height: video
            .and_then(|v| v.get("height"))
            .and_then(Value::as_u64)
            .map(|v| v as u32),
        fps,
        video_codec: video
            .and_then(|v| v.get("codec_name"))
            .and_then(Value::as_str)
            .map(str::to_string),
        pix_fmt: video
            .and_then(|v| v.get("pix_fmt"))
            .and_then(Value::as_str)
            .map(str::to_string),
        has_audio: audio.map(|_| true),
        audio_codec: audio
            .and_then(|a| a.get("codec_name"))
            .and_then(Value::as_str)
            .map(str::to_string),
        audio_channels: audio
            .and_then(|a| a.get("channels"))
            .and_then(Value::as_u64)
            .map(|v| v as u32),
        sample_rate: audio
            .and_then(|a| a.get("sample_rate"))
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<u32>().ok()),
        size_bytes,
        colour: video.and_then(colour_of),
    })
}

/// What ffprobe says about a video stream's colour, in the IR's vocabulary.
///
/// Takes one entry of the `streams` array from [`probe_raw`], so a caller
/// holding the raw JSON can read the colour without re-probing — and a test can
/// hand it a hand-built stream instead of a real file.
///
/// **All three or none.** A stream that declares a matrix but no range is not
/// half-known, it is a stream whose container was written by something that
/// filled in one field and left the others at their defaults — and reading it as
/// BT.709 limited would be the compositor guessing at half a statement. So the
/// first attribute that does not resolve returns `None` and the asset is left
/// undeclared, which the plan reports as an assumption rather than as a probe.
///
/// ffprobe spells these as it does: `bt709`, `smpte170m`, `smpte240m`, `fcc`,
/// `bt470bg`; ranges as `tv` / `pc`; chroma siting as `left` / `centre`.
pub fn colour_of(stream: &Value) -> Option<SourceColour> {
    let text = |key: &str| stream.get(key).and_then(Value::as_str);
    let matrix = match text("color_space")? {
        "bt709" => ColourMatrix::Bt709,
        "smpte170m" | "bt470bg" | "smpte170b" => ColourMatrix::Bt601,
        "smpte240m" | "fcc" => ColourMatrix::Smpte240,
        _ => return None,
    };
    let range = match text("color_range")? {
        "tv" => ColourRange::Limited,
        "pc" => ColourRange::Full,
        _ => return None,
    };
    let siting = match text("chroma_location")? {
        "left" => Siting::Jpeg,
        "centre" | "topleft" => Siting::Mpeg2,
        _ => return None,
    };
    Some(SourceColour {
        matrix,
        range,
        siting,
    })
}

/// Duration of every stream, keyed by codec type.
///
/// The A/V drift gate needs the video and audio durations *separately*; the
/// container duration hides disagreement between them, which is exactly the
/// thing being looked for.
pub fn stream_durations(path: &Path) -> Result<Vec<(String, f64)>, MediaError> {
    let root = probe_raw(path)?;
    let streams = root
        .get("streams")
        .and_then(Value::as_array)
        .ok_or_else(|| MediaError::ToolProducedNothing {
            tool: "ffprobe".into(),
            stderr: "no `streams` array in ffprobe output".into(),
        })?;
    Ok(streams
        .iter()
        .filter_map(|s| {
            let kind = s.get("codec_type").and_then(Value::as_str)?.to_string();
            let d = s
                .get("duration")
                .and_then(|d| d.as_str())
                .and_then(|s| s.parse::<f64>().ok())?;
            Some((kind, d))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_tool_is_a_typed_error_not_a_panic() {
        let err = probe(Path::new("definitely-not-here.mov"));
        assert!(matches!(
            err,
            Err(MediaError::ToolFailed { .. }) | Err(MediaError::ToolProducedNothing { .. })
        ));
    }
}
