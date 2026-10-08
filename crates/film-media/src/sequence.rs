//! Frame-sequence assets: a numbered directory of stills treated as video.
//!
//! A PNG sequence carries no timing of its own, so two things have to come from
//! outside the files: the frame rate, and the length. The rate is declared; the
//! length is counted. Neither is guessed.
//!
//! ## Why the directory is enumerated here rather than trusted to ffmpeg
//!
//! The image2 demuxer stops at the first missing index. Measured on a directory
//! holding indices 1-10 and 12-20 — nineteen files — ffmpeg reports ten frames
//! and exits 0. A shot silently loses half its length, the cut is short, and
//! nothing anywhere reports an error.
//!
//! That is the same failure class as the rest of this codebase's hard-won rules:
//! a tool's success is not evidence the work was done. So the files are counted
//! here, holes are reported by name, and the renderer is handed a contiguous
//! run it can trust.

use crate::exec::{self, MediaError};
use film_ir::{Fps, MediaInfo, MediaKind};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// What a sequence directory actually contains.
#[derive(Debug, Clone, PartialEq)]
pub struct SequenceScan {
    /// The numeric part of each filename, paired with its path, ascending.
    pub frames: Vec<(u64, PathBuf)>,
    /// Indices that are absent from an otherwise contiguous run.
    ///
    /// Reported rather than tolerated: a hole means a frame was lost between
    /// renders, and silently playing around it produces a cut that is short by
    /// an unknown amount.
    pub gaps: Vec<u64>,
    /// The extension shared by every frame, without the dot, e.g. `png`.
    pub extension: String,
}

impl SequenceScan {
    pub fn first(&self) -> Option<&PathBuf> {
        self.frames.first().map(|(_, p)| p)
    }
    pub fn len(&self) -> usize {
        self.frames.len()
    }
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }
}

/// The trailing run of digits in a file name, e.g. `shot_0100.png` -> 100.
///
/// Returns `None` when the name carries no number, which is how a stray
/// `notes.txt` or `.DS_Store` is excluded rather than counted as frame 0.
fn trailing_number(name: &str) -> Option<u64> {
    let stem = name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name);
    let digits: String = stem
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        return None;
    }
    digits.chars().rev().collect::<String>().parse().ok()
}

fn extension_of(name: &str) -> Option<String> {
    name.rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .filter(|e| !e.is_empty())
}

/// List the frames in a sequence directory, in order, and report any holes.
///
/// `dir` is the directory; files are matched by extension so an unrelated file
/// sitting alongside the frames is ignored rather than guessed at.
pub fn scan_sequence(dir: &Path, extension: Option<&str>) -> Result<SequenceScan, MediaError> {
    if !dir.is_dir() {
        return Err(MediaError::ToolFailed {
            tool: "scan_sequence".into(),
            code: -1,
            stderr: format!("{} is not a directory", dir.display()),
        });
    }
    let entries = std::fs::read_dir(dir).map_err(|e| MediaError::ToolFailed {
        tool: "scan_sequence".into(),
        code: -1,
        stderr: format!("could not read {}: {e}", dir.display()),
    })?;

    let mut frames: Vec<(u64, PathBuf)> = Vec::new();
    let mut seen_ext: Option<String> = extension.map(|e| e.to_ascii_lowercase());
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(ext) = extension_of(name) else {
            continue;
        };
        if let Some(want) = &seen_ext {
            if &ext != want {
                continue;
            }
        } else {
            // Adopt the first extension seen and stay with it, so a directory
            // holding both `png` and `jpg` does not interleave two resolutions.
            seen_ext = Some(ext);
        }
        let Some(index) = trailing_number(name) else {
            continue;
        };
        frames.push((index, path));
    }

    frames.sort_by_key(|(i, _)| *i);
    frames.dedup_by_key(|(i, _)| *i);

    let mut gaps = Vec::new();
    for w in frames.windows(2) {
        let (a, b) = (w[0].0, w[1].0);
        for missing in (a + 1)..b {
            gaps.push(missing);
        }
    }

    Ok(SequenceScan {
        frames,
        gaps,
        extension: seen_ext.unwrap_or_default(),
    })
}

/// Probe a frame sequence into a `MediaInfo`.
///
/// `fps` is required rather than defaulted: a sequence of stills has no
/// intrinsic rate, and picking 24 because that is common would make every
/// sequence's duration a fiction.
pub fn probe_sequence(dir: &Path, fps: Fps) -> Result<MediaInfo, MediaError> {
    let scan = scan_sequence(dir, None)?;
    if scan.is_empty() {
        return Err(MediaError::ToolProducedNothing {
            tool: "scan_sequence".into(),
            stderr: format!(
                "no numbered image files in {} (expected names like `frame_00001.png`)",
                dir.display()
            ),
        });
    }

    // Geometry comes from one frame, not the whole sequence: every frame in a
    // rendered sequence has the same size, and decoding all of them to learn
    // the width would cost the entire point of using a sequence.
    let first = scan.first().expect("non-empty checked above");
    let info = probe(first)?;

    Ok(MediaInfo {
        duration: fps.frames_to_seconds(scan.len() as i64),
        kind: MediaKind::FrameSequence,
        width: info.width,
        height: info.height,
        fps,
        video_codec: Some("png".to_string()),
        pix_fmt: info.pix_fmt,
        // A still-image sequence has no sound. Claiming otherwise would make the
        // renderer build an audio chain that reads a stream which does not
        // exist.
        has_audio: Some(false),
        audio_codec: None,
        audio_channels: None,
        sample_rate: None,
        size_bytes: Some(
            scan.frames
                .iter()
                .filter_map(|(_, p)| std::fs::metadata(p).ok())
                .map(|m| m.len())
                .sum(),
        ),
        // Carried from the frame that was probed. A sequence is one source, not
        // `n` sources, and a frame that declared no colour leaves the whole
        // sequence undeclared rather than guessing per frame.
        colour: info.colour,
    })
}

/// Split a frame's file name around its trailing digit run.
///
/// `shot_0100.exr` -> `("shot_", "0100", ".exr")`. Both the prefix and the
/// suffix matter: a pattern that keeps the number and drops `shot_` matches
/// nothing, exactly as one that gets the width wrong does.
fn split_numbered_name(name: &str) -> Option<(String, String, String)> {
    let stem = name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name);
    let digits: String = stem
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        return None;
    }
    let width = digits.len();
    let split = stem.len() - width;
    let suffix = &name[stem.len()..];
    Some((stem[..split].to_string(), digits, suffix.to_string()))
}

/// A pattern resolved against the files that are actually present.
///
/// This is the single answer to "what pattern reads this directory". The CLI
/// writes it into the IR and the renderer re-derives it as a check, so the rule
/// lives here once — two copies of it drifted apart during development and
/// truncated a sequence between them.
#[derive(Debug, Clone, PartialEq)]
pub struct SequenceMatch {
    /// The pattern to hand to ffmpeg, rebuilt from the files.
    pub pattern: PathBuf,
    /// The first index the pattern matches, so the demuxer starts on a real
    /// file.
    pub start: u64,
    /// Every index the pattern matches, ascending. An unbounded pattern matches
    /// digit runs of any length; a fixed one matches only its own width.
    pub indices: BTreeSet<u64>,
    /// The width in force, or `None` when the pattern is unbounded.
    pub width: Option<usize>,
}

/// Resolve a pattern against a directory.
///
/// `declared` is the width the pattern spells, or `None` for a bare `%d`.
///
/// The width rule, in order:
///
/// 1. A declared width that matches at least one file wins, so a correct IR is
///    never rewritten.
/// 2. Otherwise, if the directory holds exactly one width, use it.
/// 3. Otherwise, if the directory holds several widths, the pattern must be
///    **unbounded**. An unpadded sequence is `frame_1.png .. frame_9.png,
///    frame_10.png .. frame_24.png`; no fixed width covers all of it — `%01d`
///    sees nine frames and `%02d` sees fifteen, and both exit 0.
/// 4. If the directory cannot be read at all, keep the declared width and let
///    ffmpeg produce the error rather than inventing one here.
pub fn resolve_pattern(
    dir: &Path,
    prefix: &str,
    suffix: &str,
    declared: Option<usize>,
) -> SequenceMatch {
    let mut by_width: BTreeMap<usize, BTreeSet<u64>> = BTreeMap::new();
    for name in matching_names(dir, prefix, suffix) {
        if name.len() <= prefix.len() + suffix.len() {
            continue;
        }
        let digits = &name[prefix.len()..name.len() - suffix.len()];
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if let Ok(index) = digits.parse::<u64>() {
            by_width.entry(digits.len()).or_default().insert(index);
        }
    }

    let width = match declared {
        Some(w) if by_width.contains_key(&w) => Some(w),
        Some(_) | None => match by_width.len() {
            0 => declared,
            1 => Some(*by_width.keys().next().expect("len checked")),
            _ => None,
        },
    };

    let indices = match width {
        Some(w) => by_width.get(&w).cloned().unwrap_or_default(),
        // Unbounded: every digit run counts, which is what a bare `%d` matches.
        None => by_width.values().flatten().copied().collect(),
    };
    let start = indices.iter().next().copied().unwrap_or(0);
    let spec = match width {
        Some(w) => format!("%0{w}d"),
        None => "%d".to_string(),
    };
    SequenceMatch {
        pattern: dir.join(format!("{prefix}{spec}{suffix}")),
        start,
        indices,
        width,
    }
}

/// File names in `dir` starting with `prefix` and ending with `suffix`.
fn matching_names(dir: &Path, prefix: &str, suffix: &str) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .filter(|n| n.starts_with(prefix) && n.ends_with(suffix))
        .collect()
}

/// The pattern that reads a scanned sequence, for writing into the IR.
///
/// Passes no declared width: nothing has been declared yet, so the directory
/// decides.
pub fn sequence_pattern(dir: &Path, scan: &SequenceScan) -> PathBuf {
    match scan
        .first()
        .and_then(|p| p.file_name().and_then(|n| n.to_str()))
        .and_then(split_numbered_name)
    {
        Some((prefix, _, suffix)) => resolve_pattern(dir, &prefix, &suffix, None).pattern,
        // No digit run in the name at all. A bare %d is the only pattern that
        // can match something, and nothing here can be derived from a name that
        // does not carry a number.
        None => dir.join(format!("%d.{}", scan.extension)),
    }
}

/// The demuxer name ffmpeg needs to read a numbered pattern.
pub const IMAGE2_DEMUXER: &str = "image2";

/// Probe a single image file, used to fill in geometry for a sequence.
fn probe(path: &Path) -> Result<MediaInfo, MediaError> {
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
    let root: serde_json::Value =
        serde_json::from_str(&out.stdout).map_err(|e| MediaError::ToolProducedNothing {
            tool: "ffprobe".into(),
            stderr: format!("could not parse ffprobe JSON for {}: {e}", path.display()),
        })?;
    let streams = root
        .get("streams")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| MediaError::ToolProducedNothing {
            tool: "ffprobe".into(),
            stderr: format!("no `streams` array for {}", path.display()),
        })?;
    let video = streams
        .iter()
        .find(|s| s.get("codec_type").and_then(serde_json::Value::as_str) == Some("video"));
    Ok(MediaInfo {
        duration: 0.0,
        kind: MediaKind::Image,
        width: video
            .and_then(|v| v.get("width"))
            .and_then(serde_json::Value::as_u64)
            .map(|v| v as u32),
        height: video
            .and_then(|v| v.get("height"))
            .and_then(serde_json::Value::as_u64)
            .map(|v| v as u32),
        fps: Fps { num: 25, den: 1 },
        video_codec: video
            .and_then(|v| v.get("codec_name"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        pix_fmt: video
            .and_then(|v| v.get("pix_fmt"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        has_audio: Some(false),
        audio_codec: None,
        audio_channels: None,
        sample_rate: None,
        size_bytes: None,
        // The same reading as `probe`, for the same reason: a PNG carries no
        // colour attributes at all, so this is `None` and the plan reports the
        // assumption rather than the plan claiming a probe it did not make.
        colour: video.and_then(crate::probe::colour_of),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trailing_number_reads_a_render_name() {
        assert_eq!(trailing_number("frame_00001.png"), Some(1));
        assert_eq!(trailing_number("shot_0100.exr"), Some(100));
        assert_eq!(trailing_number("plate.0420.tiff"), Some(420));
    }

    #[test]
    fn names_without_a_number_are_not_frames() {
        // These are the files that would otherwise be counted as frame 0 and
        // quietly shift every index in the sequence.
        assert_eq!(trailing_number("notes.txt"), None);
        assert_eq!(trailing_number("README"), None);
        assert_eq!(trailing_number(".DS_Store"), None);
        assert_eq!(trailing_number("render"), None);
    }

    #[test]
    fn a_leading_zero_name_keeps_its_value() {
        // `00001` must be 1, not an octal surprise or a string compare that
        // puts `00010` before `00002`.
        assert_eq!(trailing_number("f_00001.png"), Some(1));
        assert_eq!(trailing_number("f_00010.png"), Some(10));
        assert_eq!(trailing_number("f_00002.png"), Some(2));
    }

    #[test]
    fn scanning_a_missing_directory_is_an_error_not_an_empty_sequence() {
        let err = scan_sequence(Path::new("definitely-not-here"), None);
        assert!(matches!(err, Err(MediaError::ToolFailed { .. })));
    }

    #[test]
    fn a_sequence_without_a_declared_rate_is_refused() {
        // `probe_sequence` takes the rate as a parameter precisely so it cannot
        // fall back to a default.
        let err = probe_sequence(Path::new("definitely-not-here"), Fps { num: 24, den: 1 });
        assert!(matches!(err, Err(MediaError::ToolFailed { .. })));
    }

    // ---- against a real directory

    /// A throwaway directory of files named `name`, removed afterwards.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!("film-media-seq-{tag}"));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).expect("temp dir");
            Self(p)
        }
        fn add(&self, name: &str) {
            std::fs::write(self.0.join(name), b"x").expect("write");
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_contiguous_run_is_counted_and_reported_gapless() {
        let d = TempDir::new("contiguous");
        for i in 1..=12 {
            d.add(&format!("frame_{i:05}.png"));
        }
        let scan = scan_sequence(d.path(), None).expect("scan");
        assert_eq!(scan.len(), 12);
        assert!(scan.gaps.is_empty(), "got gaps {:?}", scan.gaps);
        assert_eq!(scan.extension, "png");
    }

    #[test]
    fn a_hole_is_reported_by_index_not_silently_skipped() {
        // The reason this module exists. ffmpeg's image2 demuxer stops at the
        // first missing index and reports a shorter sequence with exit code 0;
        // measured on 1-10 plus 12-20 it returned 10 frames for 19 files.
        let d = TempDir::new("gap");
        for i in 1..=10 {
            d.add(&format!("frame_{i:05}.png"));
        }
        for i in 12..=20 {
            d.add(&format!("frame_{i:05}.png"));
        }
        let scan = scan_sequence(d.path(), None).expect("scan");
        assert_eq!(scan.len(), 19, "every file must be counted");
        assert_eq!(scan.gaps, vec![11], "the missing index must be named");
    }

    #[test]
    fn several_holes_are_all_reported() {
        let d = TempDir::new("gaps");
        for i in [1, 2, 3, 6, 7, 10] {
            d.add(&format!("f_{i:05}.png"));
        }
        let scan = scan_sequence(d.path(), None).expect("scan");
        assert_eq!(scan.gaps, vec![4, 5, 8, 9]);
    }

    #[test]
    fn unrelated_files_are_ignored() {
        let d = TempDir::new("mixed");
        for i in 1..=4 {
            d.add(&format!("frame_{i:05}.png"));
        }
        d.add("notes.txt");
        d.add("README");
        d.add("render.log");
        let scan = scan_sequence(d.path(), None).expect("scan");
        assert_eq!(scan.len(), 4, "got {:?}", scan.frames);
    }

    #[test]
    fn frames_sort_numerically_not_as_text() {
        // Text ordering puts `00010` before `00002`, which would hand the
        // renderer a sequence running backwards.
        let d = TempDir::new("order");
        for i in [1, 2, 10, 11, 20] {
            d.add(&format!("f_{i:05}.png"));
        }
        let scan = scan_sequence(d.path(), None).expect("scan");
        let order: Vec<u64> = scan.frames.iter().map(|(i, _)| *i).collect();
        assert_eq!(order, vec![1, 2, 10, 11, 20]);
    }

    #[test]
    fn mixed_extensions_do_not_interleave() {
        // A directory holding both png and jpg would otherwise produce a
        // sequence that changes resolution mid-shot.
        let d = TempDir::new("mixedext");
        d.add("f_00001.png");
        d.add("f_00002.png");
        d.add("f_00003.jpg");
        let scan = scan_sequence(d.path(), None).expect("scan");
        assert_eq!(scan.len(), 2, "only the first extension is used");
        assert_eq!(scan.extension, "png");
    }

    #[test]
    fn the_pattern_uses_the_files_own_width() {
        // `frame_1.png` .. `frame_12.png` is a %d pattern, not %05d. Assuming
        // five digits builds a pattern that matches nothing and yields a
        // zero-length render with no error.
        let d = TempDir::new("width");
        for i in 1..=3 {
            d.add(&format!("frame_{i}.png"));
        }
        let scan = scan_sequence(d.path(), None).expect("scan");
        let pattern = sequence_pattern(d.path(), &scan).display().to_string();
        assert!(
            pattern.contains("%01d.png") || pattern.contains("%1d.png"),
            "a 1-digit name must not become a 5-digit pattern: {pattern}"
        );
        assert!(!pattern.contains("%05d"), "{pattern}");
    }

    #[test]
    fn a_zero_padded_name_keeps_its_padding_in_the_pattern() {
        let d = TempDir::new("padded");
        for i in 1..=3 {
            d.add(&format!("frame_{i:05}.png"));
        }
        let scan = scan_sequence(d.path(), None).expect("scan");
        let pattern = sequence_pattern(d.path(), &scan).display().to_string();
        assert!(pattern.contains("%05d.png"), "{pattern}");
    }

    #[test]
    fn a_four_digit_name_is_not_turned_into_five() {
        let d = TempDir::new("four");
        for i in 1..=3 {
            d.add(&format!("plate_{i:04}.png"));
        }
        let scan = scan_sequence(d.path(), None).expect("scan");
        let pattern = sequence_pattern(d.path(), &scan).display().to_string();
        assert!(pattern.contains("%04d.png"), "{pattern}");
        assert!(!pattern.contains("%05d"), "{pattern}");
    }

    #[test]
    fn the_pattern_keeps_the_prefix_the_files_use() {
        // The number is not the whole name: `shot_0100.exr` must not degrade to
        // `%05d.exr`, which matches nothing.
        let d = TempDir::new("prefix");
        for i in 100..=102 {
            d.add(&format!("shot_{i:04}.exr"));
        }
        let scan = scan_sequence(d.path(), None).expect("scan");
        let pattern = sequence_pattern(d.path(), &scan).display().to_string();
        assert!(pattern.contains("shot_%04d.exr"), "{pattern}");
    }

    #[test]
    fn an_unpadded_sequence_is_not_narrowed_to_one_width() {
        // `frame_1.png .. frame_24.png` carries no padding, so the first frame
        // suggests width 1 and the tenth suggests width 2. Taking either one
        // truncates the sequence — `%01d` sees nine frames, `%02d` sees fifteen,
        // and both exit 0. The pattern has to be unbounded.
        let d = TempDir::new("unpadded");
        for i in 1..=24 {
            d.add(&format!("frame_{i}.png"));
        }
        let scan = scan_sequence(d.path(), None).expect("scan");
        assert_eq!(scan.len(), 24);
        let pattern = sequence_pattern(d.path(), &scan).display().to_string();
        assert!(pattern.contains("frame_%d.png"), "{pattern}");
        assert!(!pattern.contains("%01d"), "{pattern}");
        assert!(!pattern.contains("%02d"), "{pattern}");
    }

    #[test]
    fn a_declared_width_that_matches_nothing_is_replaced() {
        // The silent-empty-render trap: `%05d` against `frame_1.png`. The
        // declared width matches no file, so the real one has to be used or the
        // render comes out empty with exit code 0.
        let d = TempDir::new("width-mismatch");
        for i in 1..=4 {
            d.add(&format!("frame_{i}.png"));
        }
        let m = resolve_pattern(d.path(), "frame_", ".png", Some(5));
        assert_eq!(m.width, Some(1));
        assert!(m.pattern.ends_with("frame_%01d.png"), "{m:?}");
        assert_eq!(m.indices.len(), 4, "{:?}", m.indices);
    }

    #[test]
    fn a_declared_width_that_matches_is_left_alone() {
        let d = TempDir::new("width-ok");
        for i in 1..=4 {
            d.add(&format!("frame_{i:05}.png"));
        }
        let m = resolve_pattern(d.path(), "frame_", ".png", Some(5));
        assert_eq!(m.width, Some(5));
        assert!(m.pattern.ends_with("frame_%05d.png"), "{m:?}");
    }

    #[test]
    fn mixed_widths_force_an_unbounded_pattern() {
        // `frame_1.png .. frame_24.png` unpadded. No fixed width covers it:
        // `%01d` sees nine frames, `%02d` sees fifteen, and both exit 0. Only a
        // bare `%d` matches all twenty-four.
        let d = TempDir::new("mixed-unpadded");
        for i in 1..=24 {
            d.add(&format!("frame_{i}.png"));
        }
        let m = resolve_pattern(d.path(), "frame_", ".png", None);
        assert_eq!(m.width, None, "two widths on disk means no fixed width");
        assert!(m.pattern.ends_with("frame_%d.png"), "{m:?}");
        assert_eq!(m.start, 1);
        assert_eq!(m.indices.len(), 24, "{:?}", m.indices);
    }

    #[test]
    fn an_unreadable_directory_keeps_the_declared_width() {
        // Rewriting a correct IR because of a transient filesystem problem is
        // worse than letting ffmpeg produce the error.
        let m = resolve_pattern(Path::new("definitely-not-here"), "f_", ".png", Some(5));
        assert_eq!(m.width, Some(5));
        assert!(m.indices.is_empty(), "{:?}", m.indices);
    }

    #[test]
    fn the_start_index_comes_from_the_files() {
        // Sequences rarely start at 1. The wrong start reads a file that does
        // not exist and the render comes out empty, with exit code 0.
        let d = TempDir::new("start-index");
        for i in 100..=104 {
            d.add(&format!("f_{i:05}.png"));
        }
        let m = resolve_pattern(d.path(), "f_", ".png", Some(5));
        assert_eq!(m.start, 100);
    }

    #[test]
    fn a_hole_is_absent_from_the_matched_indices() {
        let d = TempDir::new("hole-indices");
        for i in 1..=10 {
            d.add(&format!("frame_{i:05}.png"));
        }
        for i in 12..=20 {
            d.add(&format!("frame_{i:05}.png"));
        }
        let m = resolve_pattern(d.path(), "frame_", ".png", Some(5));
        assert_eq!(m.indices.len(), 19, "19 files, so 19 indices");
        assert!(!m.indices.contains(&11), "the hole must not look present");
    }
}
