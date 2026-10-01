//! Deterministic measurement of a file.
//!
//! Every detector here is ffmpeg's own, not ours: `blackdetect`, `freezedetect`,
//! `silencedetect`, `ebur128` are the same code paths a broadcast QC tool uses.
//! Re-implementing them in Rust would have been the fastest way to build a
//! gate that disagrees with the industry.

use crate::exec::{self, MediaError};
use film_ir::{Fps, Frame, Shot};
use std::path::Path;

/// A time span in seconds, plus the source it came from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Span {
    pub start: f64,
    pub end: f64,
}

impl Span {
    pub fn duration(&self) -> f64 {
        (self.end - self.start).max(0.0)
    }
}

/// Shot boundaries from ffmpeg's scene-change score.
///
/// `threshold` is the minimum score to call a cut; 0.30 is a reasonable
/// documentary default. Frames land on the boundary time converted into the
/// asset's own rate, so a shot list is frame-accurate.
pub fn detect_shots(path: &Path, fps: Fps, threshold: f64) -> Result<Vec<Shot>, MediaError> {
    let vf = format!("select='gt(scene,{threshold})',metadata=print:file=-",);
    let args = vec![
        "-hide_banner".to_string(),
        "-nostats".to_string(),
        "-i".to_string(),
        path.display().to_string(),
        "-vf".to_string(),
        vf,
        "-an".to_string(),
        "-f".to_string(),
        "null".to_string(),
        "-".to_string(),
    ];
    let out = exec::run("ffmpeg", &args)?;

    // `metadata=print` writes `frame:N pts:P pts_time:T` lines to stdout.
    let mut times: Vec<f64> = Vec::new();
    for line in out.stdout.lines().chain(out.stderr.lines()) {
        if let Some(t) = line
            .split_whitespace()
            .find_map(|kv| kv.strip_prefix("pts_time:"))
            .and_then(|v| v.parse::<f64>().ok())
        {
            times.push(t);
        }
    }
    times.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    times.dedup_by(|a, b| (*a - *b).abs() < 1e-6);

    // The file is only known to be this long afterwards; the caller closes the
    // final shot. Emit boundaries here and let `close_shots` finish the list.
    let bounds: Vec<Frame> = times
        .iter()
        .map(|t| Frame(fps.seconds_to_frames(*t)))
        .collect();
    Ok(bounds
        .into_iter()
        .enumerate()
        .map(|(i, start)| Shot {
            index: i as u32,
            start,
            end: Frame(0),
            score: None,
        })
        .collect())
}

/// Close a partial shot list against a known duration, so every shot has a
/// real `end` and indices are contiguous from zero.
pub fn close_shots(mut shots: Vec<Shot>, total_frames: Frame) -> Vec<Shot> {
    if shots.is_empty() {
        return vec![Shot {
            index: 0,
            start: Frame(0),
            end: total_frames,
            score: None,
        }];
    }
    if shots[0].start.0 > 0 {
        shots.insert(
            0,
            Shot {
                index: 0,
                start: Frame(0),
                end: Frame(0),
                score: None,
            },
        );
    }
    for i in 0..shots.len() {
        shots[i].end = shots.get(i + 1).map(|n| n.start).unwrap_or(total_frames);
        shots[i].index = i as u32;
    }
    shots
}

/// Re-derive shot boundaries directly from a closed list.
pub fn shots_from_bounds(bounds: &[Frame], total_frames: Frame) -> Vec<Shot> {
    let mut all: Vec<Frame> = bounds.to_vec();
    if all.first().map(|f| f.0 != 0).unwrap_or(true) {
        all.insert(0, Frame(0));
    }
    all.push(total_frames);
    all.sort_by_key(|f| f.0);
    all.dedup_by_key(|f| f.0);
    (0..all.len().saturating_sub(1))
        .map(|i| Shot {
            index: i as u32,
            start: all[i],
            end: all.get(i + 1).copied().unwrap_or(total_frames),
            score: None,
        })
        .collect()
}

/// Silent stretches, from `silencedetect`.
pub fn detect_silence(
    path: &Path,
    noise_db: f64,
    min_duration: f64,
) -> Result<Vec<Span>, MediaError> {
    let args = vec![
        "-hide_banner".to_string(),
        "-nostats".to_string(),
        "-i".to_string(),
        path.display().to_string(),
        "-af".to_string(),
        format!("silencedetect=noise={noise_db}dB:d={min_duration}"),
        "-vn".to_string(),
        "-f".to_string(),
        "null".to_string(),
        "-".to_string(),
    ];
    let out = exec::run("ffmpeg", &args)?;
    Ok(parse_span_lines(
        &out.stderr,
        "silence_start:",
        "silence_end:",
    ))
}

/// `silencedetect` line parsing, split out so it can be tested without a
/// media file.
pub fn parse_silence(stderr: &str) -> Vec<Span> {
    parse_span_lines(stderr, "silence_start:", "silence_end:")
}

/// Integrated loudness, from `ebur128`'s final summary.
///
/// Returns `None` when the stream has no audio or the summary never arrived,
/// which is a normal outcome and not an error.
pub fn measure_loudness(path: &Path) -> Result<Option<f64>, MediaError> {
    let args = vec![
        "-hide_banner".to_string(),
        "-nostats".to_string(),
        "-i".to_string(),
        path.display().to_string(),
        "-af".to_string(),
        "ebur128=framelog=quiet".to_string(),
        "-f".to_string(),
        "null".to_string(),
        "-".to_string(),
    ];
    let out = exec::run("ffmpeg", &args)?;
    Ok(parse_ebur128(&out.stderr))
}

/// The `I:` line of the ebur128 summary is the last one printed.
pub fn parse_ebur128(stderr: &str) -> Option<f64> {
    let mut found = None;
    for line in stderr.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("I:") {
            // `I:         -14.0 LUFS`  /  `I:         -70.0 LUFS   M: -70.0 S: -70.0`
            if let Some(num) = rest.split_whitespace().next() {
                if let Ok(v) = num.parse::<f64>() {
                    found = Some(v);
                }
            }
        }
    }
    // -70 is ebur128's "silence" floor, not a real measurement.
    found.filter(|v| *v > -69.0)
}

/// Fraction of a frame that must be black before the frame counts as black.
pub const BLACK_FRAME_RATIO: f64 = 0.98;

/// Luma, in full-range terms, at or below which a pixel counts as **zero**.
///
/// `blackdetect` normalises to full range before comparing, and that is what
/// gives this number meaning: limited-range black lands on exactly 0.0. So zero
/// is not an arbitrary line — it is where a signal that has genuinely stopped
/// carrying picture sits, as opposed to one that is merely very dark.
///
/// Not 0.0 itself, though. A knife edge at zero falls off in both directions
/// once the picture is lossy-compressed: DCT ringing around bright detail puts
/// a little energy into the flats. 0.001 sits well above that noise and well
/// below one 8-bit step above zero (~0.4% full range), so a frame lifted by a
/// single code value is already clear of it.
pub const BLACK_ZERO_LUMA: f64 = 0.001;

/// The `blackdetect` filter for a given policy. Split out so the wiring can be
/// tested without spawning ffmpeg.
pub fn blackdetect_filter(min_duration: f64, pixel_black_th: f64) -> String {
    format!("blackdetect=d={min_duration}:pix_th={pixel_black_th}:pic_th={BLACK_FRAME_RATIO}")
}

/// Black-frame runs, from `blackdetect`.
///
/// This asks one question: did the picture reach **absolute zero**. Not "is it
/// dark" — dark is a look, and policing looks is not a fault check. Zero means
/// the chain stopped delivering picture, which is always a defect: a wrong
/// path, a decode failure, a scale or format mismatch, or a source that is
/// literally empty.
///
/// A frame that has been given real values is not black, however dark it looks.
/// `RGB(2,2,4)` measures about 0.9% full range and passes, so a creator who
/// wants a very dark frame has somewhere to go that is not "produce nothing".
/// film-lang does not lift blacks on anyone's behalf: that would be editing the
/// picture, and the gate's job is to report, not to hide.
pub fn detect_black(path: &Path, min_duration: f64) -> Result<Vec<Span>, MediaError> {
    let args = vec![
        "-hide_banner".to_string(),
        "-nostats".to_string(),
        "-i".to_string(),
        path.display().to_string(),
        "-vf".to_string(),
        blackdetect_filter(min_duration, BLACK_ZERO_LUMA),
        "-an".to_string(),
        "-f".to_string(),
        "null".to_string(),
        "-".to_string(),
    ];
    let out = exec::run("ffmpeg", &args)?;
    Ok(parse_span_lines(&out.stderr, "black_start:", "black_end:"))
}

/// Frozen-frame runs, from `freezedetect`.
pub fn detect_freeze(
    path: &Path,
    min_duration: f64,
    noise_db: f64,
) -> Result<Vec<Span>, MediaError> {
    let args = vec![
        "-hide_banner".to_string(),
        "-nostats".to_string(),
        "-i".to_string(),
        path.display().to_string(),
        "-vf".to_string(),
        format!("freezedetect=n={noise_db}dB:d={min_duration}"),
        "-an".to_string(),
        "-f".to_string(),
        "null".to_string(),
        "-".to_string(),
    ];
    let out = exec::run("ffmpeg", &args)?;
    Ok(parse_span_lines(
        &out.stderr,
        "freeze_start:",
        "freeze_end:",
    ))
}

/// Pull the number that follows `key` on a detector log line.
///
/// ffmpeg is not consistent about the space: `black_start:0` and
/// `silence_start: 2.5` both occur, and the value is sometimes a *separate*
/// whitespace-delimited token. Splitting on whitespace and stripping a prefix
/// silently returns `None` in the second case, which would quietly report
/// "no silence found" for a file that is full of it.
fn value_after_key(line: &str, key: &str) -> Option<f64> {
    let idx = line.find(key)?;
    let rest = line[idx + key.len()..].trim_start();
    let rest = rest.strip_prefix(':').unwrap_or(rest).trim_start();
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == '+'))
        .unwrap_or(rest.len());
    rest[..end].parse::<f64>().ok()
}

/// Parse detector output of the form `x_start: 1.234` / `x_end: 5.678`.
///
/// A start with no matching end (the detector hit end-of-file while still in
/// the run) is **not** reported: an unbounded span would be a fabricated
/// finding, and a gate that cries wolf is worse than one that stays quiet.
pub fn parse_span_lines(text: &str, start_key: &str, end_key: &str) -> Vec<Span> {
    let mut spans = Vec::new();
    let mut open: Option<f64> = None;

    for line in text.lines() {
        if let Some(v) = value_after_key(line, start_key) {
            open = Some(v);
        }
        if let Some(v) = value_after_key(line, end_key) {
            if let Some(s) = open.take() {
                spans.push(Span { start: s, end: v });
            }
        }
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLACK: &str = "\
[blackdetect @ 0x1] black_start:0 black_end:1.2 black_duration:1.2
[blackdetect @ 0x1] black_start:10.5 black_end:12 black_duration:1.5
";

    const SILENCE: &str = "\
[silencedetect @ 0x1] silence_start: 2.5
[silencedetect @ 0x1] silence_end: 4.75 | silence_duration: 2.25
[silencedetect @ 0x1] silence_start: 9
[silencedetect @ 0x1] silence_end: 9.5 | silence_duration: 0.5
";

    const EBUR: &str = "\
[Parsed_ebur128_0 @ 0x1] Summary:

  Integrated loudness:
    I:         -14.2 LUFS
    Threshold: -27.0 LUFS
";

    #[test]
    fn parses_black_spans() {
        let s = parse_span_lines(BLACK, "black_start:", "black_end:");
        assert_eq!(s.len(), 2);
        assert_eq!(
            s[0],
            Span {
                start: 0.0,
                end: 1.2
            }
        );
        assert!((s[1].duration() - 1.5).abs() < 1e-9);
    }

    /// The pixel threshold and the frame ratio are different quantities and
    /// each has to land in its own option. Wiring the pixel threshold into
    /// `pic_th` makes a colour-bar shot read as 100% black.
    #[test]
    fn the_pixel_threshold_and_the_frame_ratio_go_to_different_options() {
        let f = blackdetect_filter(0.1, 0.10);
        assert!(f.contains("pix_th=0.1"), "{f}");
        assert!(
            f.contains(&format!("pic_th={BLACK_FRAME_RATIO}")),
            "the frame ratio must stay at its own value, not take the pixel one: {f}"
        );
        assert!(
            !f.contains("pic_th=0.1,") && !f.ends_with("pic_th=0.1"),
            "the pixel value must never occupy the ratio slot: {f}"
        );
    }

    /// The threshold the gate actually uses. A frame that is merely dark has to
    /// clear this; a frame that has stopped carrying picture must not.
    ///
    /// The margin matters in both directions: above the DCT noise that lossy
    /// compression puts into the flats, and below one 8-bit step above zero, so
    /// that `RGB(2,2,4)` is a legitimate very dark frame rather than a fault.
    #[test]
    fn the_black_test_is_a_true_zero_test_not_a_darkness_test() {
        let f = blackdetect_filter(0.1, BLACK_ZERO_LUMA);
        assert!(f.contains(&format!("pix_th={BLACK_ZERO_LUMA}")), "{f}");
        assert!(
            BLACK_ZERO_LUMA > 0.0005,
            "must clear compression noise in the flats"
        );
        assert!(
            BLACK_ZERO_LUMA < 1.0 / 255.0,
            "one 8-bit step above zero must already escape it"
        );
    }

    #[test]
    fn parses_silence_spans() {
        let s = parse_silence(SILENCE);
        assert_eq!(s.len(), 2);
        assert_eq!(
            s[0],
            Span {
                start: 2.5,
                end: 4.75
            }
        );
    }

    #[test]
    fn a_start_without_an_end_is_not_reported_as_a_span() {
        // The detector hit end-of-file mid-run and never printed an end line.
        // Claiming a span we cannot bound would be a fabricated finding.
        let text = "freeze_start: 3\nfreeze_duration: 6\n";
        let s = parse_span_lines(text, "freeze_start:", "freeze_end:");
        assert!(s.is_empty(), "unbounded run must not be reported: {s:?}");
    }

    #[test]
    fn a_run_whose_end_is_the_last_line_seen_is_closed() {
        // A start, then a later unrelated end for a *different* detector run.
        let text = "black_start: 3\nblack_end: 9\n";
        let s = parse_span_lines(text, "black_start:", "black_end:");
        assert_eq!(
            s,
            vec![Span {
                start: 3.0,
                end: 9.0
            }]
        );
    }

    #[test]
    fn reads_integrated_loudness() {
        assert_eq!(parse_ebur128(EBUR), Some(-14.2));
    }

    /// ffmpeg writes `black_start:0` with no space and `silence_end: 4.75`
    /// with one. Both spellings must yield a number.
    #[test]
    fn value_is_found_with_or_without_a_space_after_the_colon() {
        assert_eq!(
            value_after_key("[b] black_start:0 rest", "black_start:"),
            Some(0.0)
        );
        assert_eq!(
            value_after_key("[b] black_start: 2.5 rest", "black_start:"),
            Some(2.5)
        );
        assert_eq!(
            value_after_key("[s] silence_end: 4.75 | d: 2.25", "silence_end:"),
            Some(4.75)
        );
        assert_eq!(
            value_after_key("[s] silence_start:2.5", "silence_start:"),
            Some(2.5)
        );
        assert_eq!(value_after_key("nothing here", "black_start:"), None);
    }

    #[test]
    fn a_silent_file_has_no_loudness_measurement() {
        assert_eq!(parse_ebur128("    I:         -70.0 LUFS"), None);
    }

    #[test]
    fn shots_are_contiguous_and_cover_the_whole_file() {
        let total = Frame(2400);
        let shots = shots_from_bounds(&[Frame(600), Frame(1200)], total);
        assert_eq!(shots.len(), 3);
        assert_eq!(shots[0].start, Frame(0));
        assert_eq!(shots[2].end, Frame(2400));
        for w in shots.windows(2) {
            assert_eq!(w[0].end, w[1].start, "shots must not gap or overlap");
        }
    }

    #[test]
    fn a_boundary_at_zero_does_not_create_an_empty_shot() {
        let shots = shots_from_bounds(&[Frame(0), Frame(600)], Frame(1200));
        assert_eq!(shots.len(), 2);
        assert!(shots.iter().all(|s| s.start < s.end));
    }

    #[test]
    fn no_boundaries_means_one_shot() {
        let shots = shots_from_bounds(&[], Frame(500));
        assert_eq!(shots.len(), 1);
        assert_eq!(
            shots[0],
            Shot {
                index: 0,
                start: Frame(0),
                end: Frame(500),
                score: None
            }
        );
    }
}
