//! Captions as an ASS file.
//!
//! ASS rather than SRT or `drawtext` because: it wraps, it positions, it
//! carries a real style block, and — decisively — it renders CJK without a
//! per-glyph `textfile` hack. The quality gate checks these boxes against a
//! platform safe area, so where they land has to be predictable.

use crate::RenderError;
use film_ir::{CaptionBody, CaptionPosition, CaptionStyle, Fps, Frame};
use std::fmt::Write as _;
use std::path::Path;

/// `#RRGGBB` / `#RRGGBBAA` -> ASS `&HAABBGGRR`.
///
/// ASS packs colour as BGR with an **inverted** alpha byte (0 = opaque), which
/// is why the channels are reversed and `255 - a` is used rather than `a`.
/// Getting the inversion wrong yields a fully transparent caption, which looks
/// like "subtitles do not render" rather than like a colour bug.
pub fn ass_color(hex: &str, default: &str) -> String {
    /// Normalise any accepted spelling to `(r, g, b, a)`, or `None`.
    fn parse_rgba(h: &str) -> Option<(u8, u8, u8, u8)> {
        let s = h.trim().trim_start_matches('#');
        let byte = |i: usize| u8::from_str_radix(s.get(i..i + 2)?, 16).ok();
        match s.len() {
            6 => Some((byte(0)?, byte(2)?, byte(4)?, 255)),
            8 => Some((byte(0)?, byte(2)?, byte(4)?, byte(6)?)),
            _ => None,
        }
    }
    let (r, g, b, a) = parse_rgba(hex)
        .or_else(|| parse_rgba(default))
        .unwrap_or((255, 255, 255, 255));
    format!("&H{:02X}{:02X}{:02X}{:02X}", 255 - a, b, g, r)
}

/// `H:MM:SS.cc` — centiseconds, because that is all ASS stores.
fn ass_time(f: Frame, fps: Fps) -> String {
    let total_cs = (f.0 as f64 * 100.0 / fps.as_f64()).round().max(0.0) as i64;
    let cs = total_cs % 100;
    let s = total_cs / 100;
    format!("{}:{:02}:{:02}.{:02}", s / 3600, (s / 60) % 60, s % 60, cs)
}

/// Literal braces open ASS override blocks; they have to be escaped or a caption
/// containing `{` silently eats the rest of the line.
fn escape_text(t: &str) -> String {
    t.replace('\\', "\\\\")
        .replace('{', "\\{")
        .replace('}', "\\}")
        .replace("\r\n", "\n")
        .replace('\n', "\\N")
}

/// Vertical alignment code: 8 top, 5 middle, 2 bottom.
fn alignment(p: CaptionPosition) -> u8 {
    match p {
        CaptionPosition::Top => 8,
        CaptionPosition::Middle => 5,
        CaptionPosition::Bottom => 2,
    }
}

/// The default style, sized for a 1080p frame and scaled to whatever the film
/// actually is. A caption that is legible at 1080p is unreadable at 720p, and
/// the safe-area gate is downstream of this.
fn style_line(style: &CaptionStyle, height: u32) -> String {
    let font = style
        .font
        .clone()
        .unwrap_or_else(|| "Noto Sans CJK SC".to_string());
    // Treat a supplied size as pixels at 1080p unless it is already tiny,
    // in which case take it literally.
    let raw = style.font_size.unwrap_or(64) as f64;
    let size = if raw <= 12.0 {
        raw
    } else {
        raw * height as f64 / 1080.0
    };
    let size = size.round().max(8.0);

    let primary = ass_color(style.color.as_deref().unwrap_or("#FFFFFF"), "#FFFFFF");
    let outline = ass_color(style.outline.as_deref().unwrap_or("#000000"), "#000000");
    let back = ass_color(
        style.back_color.as_deref().unwrap_or("#00000000"),
        "#00000000",
    );
    let pos = style.position;

    let margin_v = (height as f64 * 0.06).round() as u32;

    format!(
        "Style: Default,{font},{size:.0},{primary},{primary},{outline},{back},\
         0,0,0,0,100,100,0,0,1,{},{},{},{margin_v},{margin_v},{margin_v},1",
        style.outline_width.unwrap_or(3.0),
        style.outline_width.map(|w| w * 0.6).unwrap_or(1.5),
        alignment(pos)
    )
}

/// Render every caption clip on every caption track into one ASS file.
///
/// Returns the path written. Trimming and scaling are the renderer's job; this
/// function only decides text, timing, and styling.
pub fn write_ass(
    captions: &[(Frame, Frame, CaptionBody)],
    fps: Fps,
    width: u32,
    height: u32,
    out: &Path,
) -> Result<std::path::PathBuf, RenderError> {
    if let Some(p) = out.parent() {
        std::fs::create_dir_all(p)?;
    }

    let mut doc = String::new();
    let _ = write!(
        doc,
        "[Script Info]\n\
         ScriptType: v4.00+\n\
         PlayResX: {width}\n\
         PlayResY: {height}\n\
         WrapStyle: 0\n\
         ScaledBorderAndShadow: yes\n\
         YCbCr Matrix: TV.709\n\
         \n\
         [V4+ Styles]\n\
         Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, \
         BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, \
         BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n"
    );
    for style in caption_styles(captions) {
        let _ = writeln!(doc, "{}", style_line(&style, height));
    }
    let _ = writeln!(doc, "\n[Events]");
    let _ = writeln!(
        doc,
        "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text"
    );

    let mut n = 0usize;
    for (at, dur, body) in captions {
        if body.text.trim().is_empty() {
            continue;
        }
        let end = at.saturating_add(*dur);
        let _ = writeln!(
            doc,
            "Dialogue: 0,{},{},Default,{},0,0,0,,{}",
            ass_time(*at, fps),
            ass_time(end, fps),
            n,
            escape_text(&body.text)
        );
        n += 1;
    }

    std::fs::write(out, doc)?;
    Ok(out.to_path_buf())
}

/// The union of every distinct style referenced, so the ASS `Styles` section
/// has one line per style actually used.
fn caption_styles(captions: &[(Frame, Frame, CaptionBody)]) -> Vec<CaptionStyle> {
    let mut out: Vec<CaptionStyle> = Vec::new();
    for (_, _, body) in captions {
        let s = body.style.clone().unwrap_or_default();
        if !out.contains(&s) {
            out.push(s);
        }
    }
    if out.is_empty() {
        out.push(CaptionStyle::default());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colour_is_bgr_with_inverted_alpha() {
        // White opaque -> &H00FFFFFF ; black opaque -> &H00000000
        assert_eq!(ass_color("#FFFFFF", "#FFFFFF"), "&H00FFFFFF");
        assert_eq!(ass_color("#000000", "#000000"), "&H00000000");
        // Red #FF0000 -> BGR 00 00 FF
        assert_eq!(ass_color("#FF0000", "#FF0000"), "&H000000FF");
    }

    #[test]
    fn alpha_is_inverted_the_way_ass_expects() {
        // #RRGGBBFF is fully transparent, #RRGGBB00 fully opaque.
        assert_eq!(&ass_color("#FFFFFF00", "#FFFFFF")[..4], "&HFF");
        assert_eq!(&ass_color("#FFFFFFFF", "#FFFFFF")[..4], "&H00");
    }

    #[test]
    fn an_unparseable_colour_falls_back_to_the_default() {
        assert_eq!(ass_color("not-a-colour", "#FFFFFF"), "&H00FFFFFF");
        assert_eq!(ass_color("#GGGGGG", "#FF0000"), "&H000000FF");
    }

    #[test]
    fn timecode_is_centiseconds_within_an_hour() {
        let f = Fps { num: 25, den: 1 };
        assert_eq!(ass_time(Frame(0), f), "0:00:00.00");
        assert_eq!(ass_time(Frame(25), f), "0:00:01.00");
        assert_eq!(ass_time(Frame(25 * 61), f), "0:01:01.00");
        assert_eq!(ass_time(Frame(25 * 3600), f), "1:00:00.00");
    }

    #[test]
    fn braces_in_caption_text_are_escaped() {
        // Unescaped, `{` starts an override block and eats the rest of the line.
        assert_eq!(escape_text("a{b}c"), "a\\{b\\}c");
        assert_eq!(escape_text("line1\nline2"), "line1\\Nline2");
    }

    #[test]
    fn alignment_maps_to_ass_codes() {
        assert_eq!(alignment(CaptionPosition::Bottom), 2);
        assert_eq!(alignment(CaptionPosition::Middle), 5);
        assert_eq!(alignment(CaptionPosition::Top), 8);
    }

    #[test]
    fn font_size_scales_with_frame_height() {
        let s = CaptionStyle {
            font_size: Some(64),
            ..Default::default()
        };
        let at1080 = style_line(&s, 1080);
        let at720 = style_line(&s, 720);
        assert!(at1080.contains(",64,"), "got {at1080}");
        assert!(
            at720.contains(",43,"),
            "64px at 1080p is ~43px at 720p: {at720}"
        );
    }

    #[test]
    fn writes_a_well_formed_ass() {
        let dir = std::env::temp_dir().join("film-lang-ass-test");
        let _ = std::fs::create_dir_all(&dir);
        let out = dir.join("t.ass");
        let caps = vec![(
            Frame(0),
            Frame(48),
            CaptionBody {
                text: "第一行".into(),
                style: None,
            },
        )];
        write_ass(&caps, Fps { num: 24, den: 1 }, 1920, 1080, &out).unwrap();
        let text = std::fs::read_to_string(&out).unwrap();
        assert!(text.contains("[Script Info]"));
        assert!(text.contains("PlayResX: 1920"));
        assert!(text.contains("Style: Default"));
        assert!(text.contains("Dialogue: 0,0:00:00.00,0:00:02.00"));
        assert!(text.contains("第一行"), "CJK must survive verbatim");
        let _ = std::fs::remove_file(&out);
    }
}
