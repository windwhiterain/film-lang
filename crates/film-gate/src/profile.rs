//! Platform safe areas and the caption geometry model.
//!
//! The hard part of checking a subtitle is not the arithmetic, it is that the
//! arithmetic has to model what libass will actually do. This module is
//! deliberately **conservative**: it assumes every glyph is full-width, which
//! over-estimates line count for Latin text. Over-estimating means the gate
//! errs towards "this might be tight" rather than "this is fine" — the right
//! direction for a check whose whole job is to catch a caption hidden behind a
//! platform's own UI.

use film_ir::{CaptionBody, CaptionPosition, CaptionStyle, Film, Fps, Frame, TrackKind};

/// Inset from each edge, as a fraction of the frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SafeArea {
    pub top: f64,
    pub bottom: f64,
    pub left: f64,
    pub right: f64,
}

impl SafeArea {
    pub const fn new(top: f64, bottom: f64, left: f64, right: f64) -> Self {
        Self {
            top,
            bottom,
            left,
            right,
        }
    }
}

/// A named delivery target plus its safe area.
#[derive(Debug, Clone, Copy)]
pub struct Profile {
    pub name: &'static str,
    pub safe: SafeArea,
    /// Integrated loudness this platform expects.
    pub target_lufs: f64,
}

pub const PROFILES: &[Profile] = &[
    // EBU R95 action safe (5%) is the stricter broadcast default; title safe
    // is 10%. R95 requires 3.5% but 5% is the common practice target.
    Profile {
        name: "broadcast",
        safe: SafeArea::new(0.05, 0.05, 0.05, 0.05),
        target_lufs: -23.0,
    },
    // TikTok / Reels / Shorts: right rail of action buttons, bottom caption
    // and progress bar, top status chips.
    Profile {
        name: "tiktok",
        safe: SafeArea::new(0.12, 0.22, 0.06, 0.18),
        target_lufs: -14.0,
    },
    // Douyin is the same layout class as TikTok; kept as its own name so a
    // report can say which platform it was checked against.
    Profile {
        name: "douyin",
        safe: SafeArea::new(0.12, 0.22, 0.06, 0.18),
        target_lufs: -14.0,
    },
    // YouTube overlays controls in the lower ~10% and a title strip at the top.
    Profile {
        name: "youtube",
        safe: SafeArea::new(0.10, 0.10, 0.05, 0.05),
        target_lufs: -14.0,
    },
    // Bilibili: player controls and danmaku at the bottom.
    Profile {
        name: "bilibili",
        safe: SafeArea::new(0.08, 0.12, 0.04, 0.10),
        target_lufs: -14.0,
    },
    // Bare master: nothing but the image area, for archive delivery.
    Profile {
        name: "master",
        safe: SafeArea::new(0.0, 0.0, 0.0, 0.0),
        target_lufs: -23.0,
    },
];

pub fn profile_by_name(name: &str) -> Option<&'static Profile> {
    PROFILES.iter().find(|p| p.name.eq_ignore_ascii_case(name))
}

impl Default for Profile {
    fn default() -> Self {
        *PROFILES
            .iter()
            .find(|p| p.name == "master")
            .expect("master profile exists")
    }
}

/// Where a caption's box lands, in pixels from the top-left of the frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CaptionBox {
    pub top: f64,
    pub bottom: f64,
    pub left: f64,
    pub right: f64,
    pub lines: usize,
    pub font_size: f64,
}

/// Model a caption's rendered box.
///
/// `margin_v` and the font size come from `ass::style_line`, so this must stay
/// in step with it: a 64px font is defined as "64px at 1080p" and scaled from
/// there.
pub fn caption_box(
    body: &CaptionBody,
    style: &CaptionStyle,
    width: u32,
    height: u32,
) -> CaptionBox {
    let h = height as f64;
    let w = width as f64;

    let raw = style.font_size.unwrap_or(64) as f64;
    let font_size = if raw <= 12.0 { raw } else { raw * h / 1080.0 };

    // Full-width assumption: one glyph per font_size of line length. Latin
    // text wraps later than this, so the estimate is a safe over-count.
    let margin_v = (h * 0.06).round();
    let margin_h = (w * 0.02).round();
    let usable_w = (w - 2.0 * margin_h).max(1.0);
    let per_line = (usable_w / font_size.max(1.0)).floor().max(1.0) as usize;

    let chars = body.text.chars().count().max(1);
    // Respect explicit line breaks, then wrap what is left.
    let lines: usize = body
        .text
        .split('\n')
        .map(|l| {
            let n = l.chars().count().max(1);
            n.div_ceil(per_line).max(1)
        })
        .sum::<usize>()
        .max(chars.div_ceil(per_line));
    let lines = lines.max(1);

    let line_height = font_size * 1.2;
    let block_h = lines as f64 * line_height;

    let (top, bottom) = match style.position {
        CaptionPosition::Bottom => (h - margin_v - block_h, h - margin_v),
        CaptionPosition::Top => (margin_v, margin_v + block_h),
        CaptionPosition::Middle => {
            let t = (h - block_h) / 2.0;
            (t, t + block_h)
        }
    };

    let block_w = (per_line as f64 * font_size).min(usable_w);
    let left = (w - block_w) / 2.0;
    let right = left + block_w;

    CaptionBox {
        top,
        bottom,
        left,
        right,
        lines,
        font_size,
    }
}

/// Every caption clip in the film, with the frame it occupies.
pub fn captions_of(film: &Film) -> Vec<(Frame, Frame, CaptionBody, CaptionStyle)> {
    let mut out = Vec::new();
    for t in &film.tracks {
        if t.kind != TrackKind::Caption || t.muted {
            continue;
        }
        for c in &t.clips {
            let Some(body) = &c.caption else { continue };
            let style = body.style.clone().unwrap_or_default();
            out.push((c.at, c.source_frames(), body.clone(), style));
        }
    }
    out.sort_by_key(|(at, _, _, _)| at.0);
    out
}

/// Convert a measured cut-pop ratio to a severity.
///
/// A `pop_ratio` near 1 means a near-full-scale discontinuity between two
/// adjacent samples — that is an audible click, not a normal level change.
pub fn pop_severity(pop_ratio: f64) -> film_ir::Severity {
    use film_ir::Severity;
    if pop_ratio >= 0.85 {
        Severity::Error
    } else if pop_ratio >= 0.5 {
        Severity::Warning
    } else {
        Severity::Error // unused; callers only call this for detected pops
    }
}

/// Timecode helper kept here so gates and the CLI agree on formatting.
pub fn tc(f: Frame, fps: Fps) -> String {
    f.timecode(fps)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style(pos: CaptionPosition, size: u32) -> CaptionStyle {
        CaptionStyle {
            position: pos,
            font_size: Some(size),
            ..Default::default()
        }
    }

    fn body(t: &str) -> CaptionBody {
        CaptionBody {
            text: t.into(),
            style: None,
        }
    }

    #[test]
    fn profiles_are_addressable_by_name() {
        assert_eq!(profile_by_name("TikTok").map(|p| p.name), Some("tiktok"));
        assert!(profile_by_name("nope").is_none());
    }

    #[test]
    fn a_bottom_caption_sits_low() {
        let b = caption_box(
            &body("hello"),
            &style(CaptionPosition::Bottom, 64),
            1920,
            1080,
        );
        assert!(
            b.bottom > 1000.0,
            "bottom should be near the lower edge: {b:?}"
        );
        assert!(b.bottom <= 1080.0 && b.top > 0.0);
    }

    #[test]
    fn a_top_caption_sits_high() {
        let b = caption_box(&body("hello"), &style(CaptionPosition::Top, 64), 1920, 1080);
        assert!(b.top < 120.0, "{b:?}");
    }

    #[test]
    fn more_text_means_more_lines_means_a_taller_block() {
        let short = caption_box(&body("hi"), &style(CaptionPosition::Bottom, 64), 1920, 1080);
        let long = caption_box(
            &body(&"字".repeat(200)),
            &style(CaptionPosition::Bottom, 64),
            1920,
            1080,
        );
        assert!(long.lines > short.lines);
        assert!(
            long.top < short.top,
            "a taller block reaches higher up the frame"
        );
    }

    #[test]
    fn a_caption_the_platform_would_cover_is_detectably_high() {
        // Long text on a 9:16 frame in a bottom position is exactly the case
        // that disappears behind TikTok's own caption UI.
        let long = "这是一段很长的中文字幕".repeat(6);
        let b = caption_box(
            &body(&long),
            &style(CaptionPosition::Bottom, 72),
            1080,
            1920,
        );
        let safe = profile_by_name("tiktok").unwrap().safe;
        let safe_top = 1920.0 * (1.0 - safe.bottom);
        assert!(
            b.top < safe_top,
            "expected the block to breach the safe line: {b:?} vs {safe_top}"
        );
    }

    #[test]
    fn a_short_caption_at_the_bottom_passes_a_strict_platform() {
        let b = caption_box(&body("ok"), &style(CaptionPosition::Bottom, 64), 1080, 1920);
        let safe = profile_by_name("tiktok").unwrap().safe;
        let safe_top = 1920.0 * (1.0 - safe.bottom);
        assert!(b.top >= safe_top, "{b:?} should clear {safe_top}");
    }

    #[test]
    fn font_size_scales_with_frame_height() {
        let at1080 = caption_box(&body("x"), &style(CaptionPosition::Bottom, 64), 1920, 1080);
        let at720 = caption_box(&body("x"), &style(CaptionPosition::Bottom, 64), 1280, 720);
        assert!((at1080.font_size - 64.0).abs() < 0.5);
        assert!((at720.font_size - 42.67).abs() < 1.0);
    }
}
