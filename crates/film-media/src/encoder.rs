//! Encoder availability.
//!
//! A machine can have `h264_nvenc` compiled in and still be unable to use it —
//! the driver has to be new enough. ffmpeg then fails forty lines deep with a
//! driver-version message, which is a terrible way to learn that the encoder
//! you configured is not usable here. Checking first turns that into a
//! one-line answer with a list of what *is* available.

use crate::exec::{self, MediaError};
use std::collections::BTreeSet;

/// Every video encoder this ffmpeg build exposes, sorted.
///
/// `-encoders` writes to **stdout**, unlike the log and detector output that
/// goes to stderr. Reading the wrong stream yields an empty list, which then
/// looks like "this machine has no encoders" — a confidently wrong answer.
pub fn available_encoders() -> Result<Vec<String>, MediaError> {
    let args = vec!["-hide_banner".to_string(), "-encoders".to_string()];
    let out = exec::run("ffmpeg", &args)?;
    let parsed = parse_encoders(&out.stdout);
    if parsed.is_empty() {
        // Fall back to stderr in case a build routes it there.
        return Ok(parse_encoders(&out.stderr));
    }
    Ok(parsed)
}

/// `ffmpeg -encoders` output -> encoder names.
///
/// A real listing row is ` V....D h264_nvenc   NVIDIA NVENC H.264 encoder`:
/// one space of padding, then **six** capability flags, then the name. Getting
/// that offset wrong does not fail loudly — it silently yields `"D"` for every
/// row, which reads as "this machine has no video encoders".
///
/// Two guards keep the legend and separator lines out of the result. Lines
/// like ` V..... = Video` also carry a `V` flag but their next token is `=`,
/// and ` ------` is dashes; neither is an identifier. Encoder names are
/// `[A-Za-z0-9_]`, so anything else is dropped.
pub fn parse_encoders(text: &str) -> Vec<String> {
    let mut set = BTreeSet::new();
    for raw in text.lines() {
        let line = raw.trim_start();
        // Six flag columns, a space, then at least one name character.
        let (Some(flags), Some(after)) = (line.get(..6), line.get(6..)) else {
            continue;
        };
        if !flags.contains('V') {
            continue;
        }
        let name = after.split_whitespace().next().unwrap_or("");
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        set.insert(name.to_string());
    }
    set.into_iter().collect()
}

/// The codec a name refers to, independent of vendor and packaging.
///
/// `h264_nvenc`, `h264_amf` and `libx264` all mean H.264. Matching on the
/// vendor prefix would never connect them, and it is exactly that connection a
/// fallback needs: swapping `h264_nvenc` for `libx264` keeps the codec the
/// caller asked for and only changes who does the work.
pub fn codec_key(name: &str) -> String {
    let n = name.to_ascii_lowercase();
    // 265 is checked before 264 because `libx265` and `hevc` both carry it.
    if n.contains("265") || n.contains("hevc") {
        "265".into()
    } else if n.contains("av1") {
        "av1".into()
    } else if n.contains("vp9") {
        "vp9".into()
    } else if n.contains("264") {
        "264".into()
    } else {
        n
    }
}

/// What can stand in for `wanted` on this machine, best first.
///
/// `available` is the **listed** encoder set from `-encoders`, which still
/// contains encoders that cannot open, so a candidate is only a candidate.
/// The ordering is preference, not proof: the highest-ranked substitute is
/// often another hardware encoder with the same stale driver, and recommending
/// it just moves the failure. Callers that need a name they can rely on should
/// use [`working_substitute_for`], which verifies before it speaks.
pub fn substitute_for(wanted: &str, available: &[String]) -> Option<String> {
    if available.iter().any(|a| a == wanted) {
        return None;
    }
    substitute_candidates(wanted, available).into_iter().next()
}

/// Substitutes for `wanted` ordered by how much the caller gives up:
/// same vendor and codec, then same vendor with a different codec (keeps the
/// GPU path, which is the expensive part), then same codec on any hardware.
/// `wanted` itself is never a candidate — a listed-but-unusable encoder must
/// not be reported as the fix for itself.
pub fn substitute_candidates(wanted: &str, available: &[String]) -> Vec<String> {
    let vendor = wanted.rsplit_once('_').map(|(_, v)| v).unwrap_or_default();
    let want_codec = codec_key(wanted);
    let mut ranked: Vec<(u8, &String)> = available
        .iter()
        .filter(|a| a.as_str() != wanted)
        .filter_map(|a| {
            let same_vendor = !vendor.is_empty() && a.ends_with(vendor);
            let same_codec = codec_key(a) == want_codec;
            let score = match (same_vendor, same_codec) {
                (true, true) => 0,
                (true, false) => 1,
                (false, true) => 2,
                (false, false) => return None,
            };
            Some((score, a))
        })
        .collect();
    // Ties are alphabetical so the same machine always gets the same advice.
    ranked.sort_by(|x, y| x.0.cmp(&y.0).then_with(|| x.1.cmp(y.1)));
    ranked.into_iter().map(|(_, a)| a.clone()).collect()
}

/// The best substitute that is *proven* to open here, or `None`.
///
/// Ranking alone is not enough: on a machine with one stale driver, the top
/// candidates are usually more of the same broken hardware. Each candidate is
/// opened on a one-frame synthetic source, so the returned name is one the
/// caller can actually use. `max_probe` bounds the cost — probing spawns
/// ffmpeg, and this only runs on the failure path.
pub fn working_substitute_for(
    wanted: &str,
    available: &[String],
    max_probe: usize,
) -> Option<String> {
    substitute_candidates(wanted, available)
        .into_iter()
        .take(max_probe)
        .find(|c| encoder_works(c).unwrap_or(false))
}

/// Encoders of the same codec as `wanted`, for a human-facing list.
///
/// The point of listing them is to let someone pick, so the software encoders
/// belong in the list. Filtering on a `h264`/`hevc` prefix hides `libx264`,
/// which on a machine with no working hardware encoder is the most useful name
/// on the screen.
pub fn same_codec_peers(wanted: &str, available: &[String]) -> Vec<String> {
    let want = codec_key(wanted);
    let mut peers: Vec<String> = available
        .iter()
        .filter(|a| a.as_str() != wanted && codec_key(a) == want)
        .cloned()
        .collect();
    peers.sort();
    peers.dedup();
    peers
}

/// Is `name` usable here?
///
/// Presence in `-encoders` is necessary but not sufficient for hardware
/// encoders; a driver too old still lists them. So the check actually opens the
/// encoder on a one-frame synthetic source, which is the only way to find out.
pub fn encoder_works(name: &str) -> Result<bool, MediaError> {
    encoder_works_with(name, &[])
}

/// Is `name` usable **with these exact options**?
///
/// Checking that an encoder opens is not the same as checking that a given
/// command line works: hardware families each take different quality flags, and
/// passing one family's flags to another fails only when the encoder initialises
/// — after the check has already said yes. Probing with the real flags keeps the
/// answer honest.
pub fn encoder_works_with(name: &str, extra: &[String]) -> Result<bool, MediaError> {
    let mut args = vec![
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        "-f".to_string(),
        "lavfi".to_string(),
        "-i".to_string(),
        "color=c=black:s=64x64:r=1:d=1".to_string(),
        "-frames:v".to_string(),
        "1".to_string(),
        "-c:v".to_string(),
        name.to_string(),
    ];
    args.extend_from_slice(extra);
    args.extend(["-f".to_string(), "null".to_string(), "-".to_string()]);
    match exec::run("ffmpeg", &args) {
        Ok(_) => Ok(true),
        Err(_) => Ok(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
Encoders:
 V..... = Video
 A..... = Audio
 ------
 V....D a64multi             Multicolor charset for Commodore 64
 V....D h264_nvenc           NVIDIA NVENC H.264 encoder
 V..... libx264              libx264 H.264 / AVC / MPEG-4 AVC
 V..... libx265              libx265 H.265 / AVC
 A....D aac                  AAC (Advanced Audio Coding)
";

    #[test]
    fn only_video_encoders_are_listed() {
        let e = parse_encoders(SAMPLE);
        assert!(e.contains(&"h264_nvenc".to_string()));
        assert!(e.contains(&"libx264".to_string()));
        assert!(
            !e.contains(&"aac".to_string()),
            "audio is not a video encoder"
        );
    }

    #[test]
    fn the_list_is_sorted_and_deduplicated() {
        let e = parse_encoders(SAMPLE);
        let mut sorted = e.clone();
        sorted.sort();
        assert_eq!(e, sorted);
    }

    #[test]
    fn a_nvenc_encoder_is_substituted_by_another_nvenc_one_first() {
        let available = vec!["libx264".into(), "h264_qsv".into(), "h264_nvenc".into()];
        assert_eq!(
            substitute_for("hevc_nvenc", &available),
            Some("h264_nvenc".into()),
            "prefer the same vendor even when the codec differs"
        );
    }

    #[test]
    fn with_no_same_vendor_option_it_falls_back_to_the_same_codec() {
        let available = vec!["libx264".into(), "libx265".into()];
        assert_eq!(
            substitute_for("h264_nvenc", &available),
            Some("libx264".into())
        );
    }

    #[test]
    fn an_available_encoder_is_never_substituted() {
        let available = vec!["libx264".into(), "h264_nvenc".into()];
        assert_eq!(substitute_for("h264_nvenc", &available), None);
    }

    /// The best case: the exact vendor and codec are both available, so that
    /// one must win over a same-vendor encoder of a different codec.
    #[test]
    fn the_same_vendor_and_codec_beats_the_same_vendor_alone() {
        let available = vec!["h264_nvenc".into(), "hevc_nvenc".into(), "libx264".into()];
        assert_eq!(
            substitute_for("h264_nvenc_2", &available),
            Some("h264_nvenc".into())
        );
    }

    /// Matching has to key on the codec, not the vendor prefix, or `libx264`
    /// is never a candidate for `h264_nvenc`.
    #[test]
    fn software_and_hardware_encoders_of_one_codec_are_interchangeable() {
        let available = vec!["libx265".into(), "h264_nvenc".into()];
        assert_eq!(
            substitute_for("h264_amf", &available),
            Some("h264_nvenc".into())
        );
        assert_eq!(
            substitute_for("hevc_qsv", &available),
            Some("libx265".into())
        );
    }

    /// The bug this whole function exists to prevent: telling someone to switch
    /// to an encoder that is broken in the same way as the one they have.
    #[test]
    fn a_listed_but_unusable_encoder_is_never_offered_as_its_own_replacement() {
        let listed = vec![
            "h264_nvenc".into(),
            "hevc_nvenc".into(),
            "h264_amf".into(),
            "h264_qsv".into(),
            "libx264".into(),
        ];
        let candidates = substitute_candidates("h264_nvenc", &listed);
        assert!(
            !candidates.contains(&"h264_nvenc".to_string()),
            "must not suggest the encoder that just failed: {candidates:?}"
        );
        assert_eq!(candidates.first().map(String::as_str), Some("hevc_nvenc"));
        assert!(
            candidates.contains(&"libx264".to_string()),
            "the software encoder is the most reliable option and must be in the list: {candidates:?}"
        );
    }

    #[test]
    fn candidates_ranked_by_how_much_the_caller_gives_up() {
        let listed = vec![
            "libx265".into(),
            "h264_qsv".into(),
            "hevc_nvenc".into(),
            "libx264".into(),
        ];
        assert_eq!(
            substitute_candidates("h264_nvenc", &listed),
            vec!["hevc_nvenc", "h264_qsv", "libx264"],
            "same vendor first, then same codec alphabetically"
        );
    }

    /// An encoder of a different codec on a different vendor is not a
    /// substitute — it would change the deliverable, not just the hardware.
    #[test]
    fn an_unrelated_codec_is_not_offered_as_a_replacement() {
        let listed = vec!["libx265".into(), "mpeg4".into()];
        assert!(substitute_candidates("h264_nvenc", &listed).is_empty());
        assert!(same_codec_peers("h264_nvenc", &listed).is_empty());
    }

    /// The list a human reads has to include the software encoders, or the one
    /// name that fixes a machine with no working GPU is missing from the screen.
    #[test]
    fn the_suggestion_list_includes_software_encoders() {
        let listed = vec![
            "h264_nvenc".into(),
            "h264_qsv".into(),
            "libx264".into(),
            "libx265".into(),
        ];
        assert_eq!(
            same_codec_peers("h264_nvenc", &listed),
            vec!["h264_qsv", "libx264"]
        );
    }

    #[test]
    fn an_empty_ffmpeg_output_parses_to_nothing() {
        assert!(parse_encoders("").is_empty());
    }

    /// The real shape of `ffmpeg -encoders` on a build with hardware encoders
    /// compiled in. Guards the column offset the parser depends on.
    #[test]
    fn parses_the_real_listing_format() {
        let real = "\
Encoders:
 V..... = Video
 A..... = Audio
 S..... = Subtitle
 .F.... = Frame-level multithreading
 ------
 V....D h264_nvenc           NVIDIA NVENC H.264 encoder (codec h264)
 V....D h264_qsv             Intel Quick Sync H.264 encoder (codec h264)
 V..... libx264              libx264 H.264 / AVC (codec h264)
 A....D aac                  AAC (codec aac)
";
        let e = parse_encoders(real);
        assert!(e.contains(&"h264_nvenc".to_string()));
        assert!(e.contains(&"libx264".to_string()));
        assert!(!e.contains(&"aac".to_string()));
        assert_eq!(
            e.len(),
            3,
            "legend and separator lines must not be read as encoders: {e:?}"
        );
    }

    /// The legend row ` V..... = Video` carries a `V` flag just like a real
    /// encoder, so column arithmetic alone cannot reject it. This is the case
    /// that made the parser return `"D"` for every row on a live machine.
    #[test]
    fn the_capability_legend_is_not_mistaken_for_encoders() {
        let e = parse_encoders(SAMPLE);
        for bogus in ["D", ".", "=", "-", "Video", "Audio", "Video\n"] {
            assert!(
                !e.iter().any(|x| x == bogus),
                "{bogus:?} is layout, not an encoder: {e:?}"
            );
        }
    }

    /// An encoder name never contains a space or punctuation; anything else in
    /// that column means the row is not an encoder row.
    #[test]
    fn a_row_whose_name_column_is_a_symbol_is_rejected() {
        let e = parse_encoders(" V..... = Video\n V....D = Frame threading\n");
        assert!(e.is_empty(), "got {e:?}");
    }
}
