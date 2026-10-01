//! What a frame sequence looks like on disk, and how to hand it to ffmpeg.
//!
//! A numbered sequence is spelled as a printf pattern — `render/frame_%05d.png`
//! — and three facts have to be recovered from it: the digit width, the first
//! index, and whether the run is actually complete. Every one of them is a trap,
//! and none of them is reported by ffmpeg.
//!
//! Measured on ffmpeg 9.0.2:
//!
//! - A pattern matching no file produces an empty render and exit code 0.
//! - A hole in the numbering truncates the sequence. Nineteen files numbered
//!   1-10 and 12-20 render as ten frames, exit code 0.
//!
//! Both are the same failure this codebase has been bitten by elsewhere: the
//! tool reports success without having done the work. So the width is read from
//! the files rather than trusted from the pattern, and the render is stopped
//! before ffmpeg starts when the numbering is incomplete.

use crate::RenderError;
use film_ir::{Asset, Film, MediaKind};
use film_media::IMAGE2_DEMUXER;
use std::path::{Path, PathBuf};

/// The options that must precede a given input's `-i`, and the `-i` value
/// itself.
///
/// Empty prefix for an ordinary file, and the input is used unchanged. A frame
/// sequence's rate and first index are *input* options, so they have to sit
/// before the `-i`; placed after it they are read as output options, the
/// demuxer falls back to 25fps, and a declared 24fps sequence renders at the
/// wrong length without anything failing.
///
/// The pattern handed to ffmpeg is the one derived from the files, not the one
/// spelled in the IR: `%05d` against files named `frame_1` matches nothing. A
/// width that does match is kept exactly as written, so a correct IR is never
/// rewritten.
pub fn input_prefix(asset: &Asset, full: &Path, root: &Path) -> (Vec<String>, PathBuf) {
    if asset.media.kind != MediaKind::FrameSequence {
        return (Vec::new(), full.to_path_buf());
    }
    let pattern = full
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string();
    let Some((prefix, suffix)) = split_printf(&pattern) else {
        // Not a printf pattern at all. The image2 demuxer cannot read it, so
        // name the demuxer explicitly rather than producing an empty render.
        return (vec!["-f".into(), IMAGE2_DEMUXER.into()], full.to_path_buf());
    };
    let dir = sequence_dir(full, root);
    let m = film_media::resolve_pattern(&dir, &prefix, &suffix, declared_width(&pattern));
    (
        vec![
            "-f".into(),
            IMAGE2_DEMUXER.into(),
            "-framerate".into(),
            asset.media.fps.to_string(),
            "-start_number".into(),
            m.start.to_string(),
        ],
        m.pattern,
    )
}

/// Refuse to render a sequence that the files on disk do not support.
///
/// Two checks, both for a failure ffmpeg would report as success:
///
/// - **The pattern matches nothing.** Handled by [`input_prefix`], which
///   substitutes the width the files really have. Only a directory that matches
///   no width at all reaches this function as an error.
/// - **A hole in the numbering.** Not repairable here. Renumbering would change
///   which frame lands on which timeline position, and stopping short is
///   exactly what the demuxer already does on its own. So the missing indices
///   are named and the render stops.
///
/// The span checked is the one the clips actually use, not the whole directory,
/// so a sequence rendered in several passes and trimmed in the middle is not
/// rejected for frames no shot references.
pub fn verify_sequences(film: &Film, root: &Path) -> Result<(), RenderError> {
    for asset in &film.assets {
        if asset.media.kind != MediaKind::FrameSequence {
            continue;
        }
        let p = Path::new(&asset.path);
        let full = if p.is_absolute() {
            p.to_path_buf()
        } else {
            root.join(p)
        };
        let pattern = asset.path.clone();
        let Some(name) = full.file_name().and_then(|n| n.to_str()) else {
            return Err(sequence_problem(
                &asset.id,
                &pattern,
                "the path has no file name to read a pattern from",
            ));
        };
        let Some((prefix, suffix)) = split_printf(name) else {
            return Err(sequence_problem(
                &asset.id,
                &pattern,
                &format!(
                    "`{name}` is not a printf pattern. A frame sequence is spelled \
                     like `frame_%05d.png`, where the digits stand in for the frame number."
                ),
            ));
        };
        let dir = sequence_dir(&full, root);
        let m = film_media::resolve_pattern(&dir, &prefix, &suffix, declared_width(name));

        if m.indices.is_empty() {
            return Err(sequence_problem(
                &asset.id,
                &pattern,
                &format!(
                    "no file in {} matches `{}`",
                    dir.display(),
                    m.pattern.display()
                ),
            ));
        }

        let Some((lo, hi)) = used_span(film, &asset.id, m.start) else {
            continue;
        };
        let missing: Vec<u64> = (lo..=hi).filter(|i| !m.indices.contains(i)).collect();
        if !missing.is_empty() {
            return Err(sequence_problem(
                &asset.id,
                &pattern,
                &format!(
                    "frame{} {} missing from the used range {lo}..={hi}. ffmpeg's image2 \
                     demuxer stops at the first hole, so this shot would render short \
                     with no error. Restore the file{} or trim the clip to end at frame {}.",
                    if missing.len() == 1 { " " } else { "s" },
                    describe(&missing),
                    if missing.len() == 1 { "" } else { "s" },
                    missing[0] - m.start,
                ),
            ));
        }
    }
    Ok(())
}

/// The range of sequence indices the clips on this asset actually read.
///
/// `src_out` is an exclusive out-point — a clip reading 0..4 touches four
/// frames — so the last index a clip reaches is `src_out - 1`. Counting it as
/// inclusive asks for a frame one past the end and reports it missing.
///
/// `None` when no clip uses the asset, so a stale entry does not fail a render
/// that does not depend on it.
fn used_span(film: &Film, asset_id: &str, first_index: u64) -> Option<(u64, u64)> {
    let mut lo = u64::MAX;
    let mut hi = 0u64;
    let mut any = false;
    for track in &film.tracks {
        for clip in &track.clips {
            if clip.asset != asset_id {
                continue;
            }
            any = true;
            lo = lo.min(first_index + clip.src_in.0.max(0) as u64);
            hi = hi.max(first_index + (clip.src_out.0 - 1).max(0) as u64);
        }
    }
    any.then(|| (lo, hi))
}

/// A missing-index list short enough to read: `11` alone, or `11, 12, 13`.
fn describe(indices: &[u64]) -> String {
    const SHOWN: usize = 8;
    if indices.len() <= SHOWN {
        return indices
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(", ");
    }
    format!(
        "{} through {} ({} more)",
        indices[0],
        indices[indices.len() - 1],
        indices.len() - SHOWN
    )
}

fn sequence_problem(asset: &str, pattern: &str, problem: &str) -> RenderError {
    RenderError::SequenceProblem {
        asset: asset.to_string(),
        pattern: pattern.to_string(),
        problem: problem.to_string(),
    }
}

/// The directory holding a sequence's frames, from an absolute or IR-relative
/// pattern.
pub fn sequence_dir(full: &Path, root: &Path) -> PathBuf {
    if full.is_absolute() {
        full.parent().map(Path::to_path_buf).unwrap_or_default()
    } else {
        root.join(full)
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default()
    }
}

/// Split `frame_%05d.png` into `("frame_", ".png")`.
///
/// The width is deliberately not returned here. `%05d` spells the width as a
/// zero-padded field, so the digits after the `%` are `05` — a fill flag plus a
/// width, not a two-digit width. Reading them as a count gives `%05d` a width
/// of 2, and the resulting pattern matches nothing.
pub fn split_printf(name: &str) -> Option<(String, String)> {
    let start = name.find('%')?;
    let rest = &name[start + 1..];
    let spec: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '0')
        .collect();
    let after = &rest[spec.len()..];
    if !after.starts_with('d') && !after.starts_with('i') {
        return None;
    }
    let tail = &after[1..];
    Some((name[..start].to_string(), tail.to_string()))
}

/// The width a pattern spells, e.g. `%05d` -> 5, `%d` -> `None`.
///
/// `%05d` is a fill flag `0` plus a width `5`. A bare `%d` places no bound on
/// the width, which is reported as `None` so the files decide.
pub fn declared_width(pattern: &str) -> Option<usize> {
    let start = pattern.find('%')?;
    let mut rest = &pattern[start + 1..];
    let flags = rest
        .chars()
        .take_while(|c| matches!(c, '-' | '+' | ' ' | '#' | '0'))
        .count();
    rest = &rest[flags..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use film_ir::{Clip, Fps, Frame, MediaInfo};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!("film-render-seq-{tag}"));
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

    fn sequence_asset(id: &str, path: &Path) -> Asset {
        Asset {
            id: id.to_string(),
            path: path.display().to_string(),
            media: MediaInfo {
                kind: MediaKind::FrameSequence,
                fps: Fps { num: 24, den: 1 },
                duration: 1.0,
                width: Some(320),
                height: Some(180),
                video_codec: Some("png".into()),
                pix_fmt: None,
                has_audio: Some(false),
                audio_codec: None,
                audio_channels: None,
                sample_rate: None,
                size_bytes: None,
            },
            rights: None,
            shots: Vec::new(),
            frames: None,
        }
    }

    fn clip(asset: &str, src_in: i64, src_out: i64) -> Clip {
        Clip {
            id: "c1".into(),
            asset: asset.to_string(),
            src_in: Frame(src_in),
            src_out: Frame(src_out),
            at: Frame(0),
            speed: 1.0,
            speed_curve: None,
            transition_in: None,
            filters: Vec::new(),
            caption: None,
            intent: None,
            evidence: None,
        }
    }

    #[test]
    fn a_pattern_is_split_into_prefix_and_suffix() {
        assert_eq!(
            split_printf("frame_%05d.png"),
            Some(("frame_".to_string(), ".png".to_string()))
        );
        assert_eq!(
            split_printf("shot.%04d.exr"),
            Some(("shot.".to_string(), ".exr".to_string()))
        );
        assert_eq!(split_printf("frame_00001.png"), None);
        assert_eq!(split_printf("frame_%s.png"), None);
    }

    #[test]
    fn a_zero_fill_flag_is_not_part_of_the_width() {
        // Reading `%05d` as the number 5 is right; reading the digit run `05`
        // as a count gives 2, and a pattern built from that matches nothing.
        assert_eq!(declared_width("frame_%05d.png"), Some(5));
        assert_eq!(declared_width("frame_%5d.png"), Some(5));
        assert_eq!(declared_width("frame_%4d.exr"), Some(4));
        assert_eq!(declared_width("frame_%03d.png"), Some(3));
    }

    #[test]
    fn an_unbounded_pattern_leaves_the_width_to_the_files() {
        assert_eq!(declared_width("frame_%d.png"), None);
    }

    #[test]
    fn a_complete_sequence_passes_the_preflight() {
        let d = TempDir::new("ok");
        for i in 100..104 {
            d.add(&format!("frame_{i:05}.png"));
        }
        let a = sequence_asset("s", &d.path().join("frame_%05d.png"));
        let f = Film {
            assets: vec![a],
            tracks: vec![film_ir::Track {
                id: "V1".into(),
                kind: film_ir::TrackKind::Video,
                muted: false,
                clips: vec![clip("s", 0, 4)],
            }],
            ..Default::default()
        };
        assert!(verify_sequences(&f, d.path()).is_ok());
    }

    #[test]
    fn a_hole_in_the_used_range_stops_the_render_and_names_the_frame() {
        // The measured failure: 19 files numbered 1-10 and 12-20 render as ten
        // frames and exit 0.
        let d = TempDir::new("hole");
        for i in 1..=10 {
            d.add(&format!("frame_{i:05}.png"));
        }
        for i in 12..=20 {
            d.add(&format!("frame_{i:05}.png"));
        }
        let a = sequence_asset("s", &d.path().join("frame_%05d.png"));
        let f = Film {
            assets: vec![a],
            tracks: vec![film_ir::Track {
                id: "V1".into(),
                kind: film_ir::TrackKind::Video,
                muted: false,
                clips: vec![clip("s", 0, 19)],
            }],
            ..Default::default()
        };
        let err = verify_sequences(&f, d.path()).expect_err("a hole must stop the render");
        let text = err.to_string();
        assert!(text.contains("11"), "must name the missing frame: {text}");
        assert!(text.contains("would render short"), "{text}");
    }

    #[test]
    fn a_hole_outside_the_used_range_is_not_an_error() {
        // A sequence trimmed in the middle is legitimate; only the frames a shot
        // reads have to exist.
        let d = TempDir::new("hole-outside");
        for i in 1..=10 {
            d.add(&format!("frame_{i:05}.png"));
        }
        for i in 12..=20 {
            d.add(&format!("frame_{i:05}.png"));
        }
        let a = sequence_asset("s", &d.path().join("frame_%05d.png"));
        let f = Film {
            assets: vec![a],
            tracks: vec![film_ir::Track {
                id: "V1".into(),
                kind: film_ir::TrackKind::Video,
                muted: false,
                clips: vec![clip("s", 0, 10)],
            }],
            ..Default::default()
        };
        assert!(
            verify_sequences(&f, d.path()).is_ok(),
            "frame 11 is past the end of the clip and is not this render's problem"
        );
    }

    #[test]
    fn a_pattern_matching_nothing_is_an_error_not_an_empty_render() {
        let d = TempDir::new("nomatch");
        d.add("notes.txt");
        let a = sequence_asset("s", &d.path().join("frame_%05d.png"));
        let f = Film {
            assets: vec![a],
            tracks: vec![film_ir::Track {
                id: "V1".into(),
                kind: film_ir::TrackKind::Video,
                muted: false,
                clips: vec![clip("s", 0, 4)],
            }],
            ..Default::default()
        };
        let err = verify_sequences(&f, d.path()).expect_err("must not render empty");
        assert!(err.to_string().contains("no file"), "{err}");
    }

    #[test]
    fn a_path_that_is_not_a_pattern_is_rejected_by_name() {
        let d = TempDir::new("notpattern");
        for i in 1..=3 {
            d.add(&format!("frame_{i:05}.png"));
        }
        let a = sequence_asset("s", &d.path().join("frame_00001.png"));
        let f = Film {
            assets: vec![a],
            tracks: vec![film_ir::Track {
                id: "V1".into(),
                kind: film_ir::TrackKind::Video,
                muted: false,
                clips: vec![clip("s", 0, 3)],
            }],
            ..Default::default()
        };
        let err = verify_sequences(&f, d.path()).expect_err("must name the problem");
        assert!(err.to_string().contains("not a printf pattern"), "{err}");
    }

    #[test]
    fn the_emitted_input_carries_the_rate_start_and_corrected_pattern() {
        let d = TempDir::new("input");
        for i in 100..104 {
            d.add(&format!("frame_{i:05}.png"));
        }
        let a = sequence_asset("s", &d.path().join("frame_%05d.png"));
        let (args, resolved) = input_prefix(&a, Path::new(&a.path), d.path());
        let joined = args.join(" ");
        assert!(joined.contains("-f image2"), "{joined}");
        assert!(joined.contains("-framerate 24"), "{joined}");
        // A sequence rarely starts at 1; the wrong start reads a file that does
        // not exist and the render comes out empty.
        assert!(joined.contains("-start_number 100"), "{joined}");
        assert!(resolved.ends_with("frame_%05d.png"), "{resolved:?}");
    }

    #[test]
    fn the_corrected_width_reaches_the_input_not_just_the_start_number() {
        // The bug this module exists for: the width was derived from the files
        // and then used only for `-start_number`, while the pattern handed to
        // `-i` kept the width from the IR and matched nothing.
        let d = TempDir::new("corrected");
        for i in 1..=4 {
            d.add(&format!("frame_{i}.png"));
        }
        let a = sequence_asset("s", &d.path().join("frame_%05d.png"));
        let (_, resolved) = input_prefix(&a, Path::new(&a.path), d.path());
        assert!(
            resolved.ends_with("frame_%01d.png"),
            "the input must carry the width the files have: {resolved:?}"
        );
    }
}
