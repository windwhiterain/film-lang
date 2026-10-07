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

/// The alpha byte of a `#RRGGBBAA` colour, or 0 when absent or unparseable.
///
/// `AA = 00` is fully transparent, so it is the one value that means "no
/// visible background"; anything else is a background the viewer can see.
fn alpha_of(hex: Option<&str>) -> u8 {
    hex.and_then(parse_rgba).map(|(_, _, _, a)| a).unwrap_or(0)
}

/// `#RRGGBB` / `#RRGGBBAA` -> ASS `&HAABBGGRR`.
///
/// ASS packs colour as BGR with an **inverted** alpha byte (0 = opaque), which
/// is why the channels are reversed and `255 - a` is used rather than `a`.
/// Getting the inversion wrong yields a fully transparent caption, which looks
/// like "subtitles do not render" rather than like a colour bug.
pub fn ass_color(hex: &str, default: &str) -> String {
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

/// ASS style name for the `i`th distinct style.
///
/// Names must be **unique**: libass resolves a `Dialogue` style by name, so two
/// styles filed under one name means the later one silently wins and the whole
/// film renders in the last style that happened to be written. `CaptionStyle`
/// carries no user-supplied name, so an index in first-appearance order cannot
/// collide with anything a film could ask for — and it deliberately never
/// spells `Default`, so a dangling reference falls back to libass's own
/// `Default` instead of quietly inheriting some other caption's look.
fn style_name(index: usize) -> String {
    format!("flcap{index}")
}

/// The style as one ASS `Style:` line, filed under `name`.
///
/// A caption that is legible at 1080p is unreadable at 720p, so a supplied size
/// is scaled to the film; the safe-area gate is downstream of this.
fn style_line(name: &str, style: &CaptionStyle, height: u32) -> String {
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

    // ASS `BorderStyle`: 1 = outline + drop shadow, which never draws
    // `BackColour`; 3 = opaque box, which does. A style that asks for a visible
    // background only ever gets one under 3 — otherwise `back_color` is written
    // to the file and then ignored, which is what made the quote captions lose
    // their box while the field still looked correctly filled in. Under 3 the
    // `Outline` field becomes the box padding, so outline width still reads.
    let border = if alpha_of(style.back_color.as_deref()) > 0 {
        3
    } else {
        1
    };

    format!(
        "Style: {name},{font},{size:.0},{primary},{primary},{outline},{back},\
         0,0,0,0,100,100,0,0,{border},{},{},{},{margin_v},{margin_v},{margin_v},1",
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
    // One row per distinct style, each under its own name, plus the index each
    // caption resolves to. Collecting the styles without carrying the name
    // through to the `Dialogue` lines is the failure mode this prevents: file
    // two distinct styles under one name (as `Default` once did) and libass
    // applies the last row to every line in the film.
    let (table, named) = style_table(captions);
    for (name, style) in &table {
        let _ = writeln!(doc, "{}", style_line(name, style, height));
    }
    let _ = writeln!(doc, "\n[Events]");
    let _ = writeln!(
        doc,
        "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text"
    );

    let mut n = 0usize;
    for ((at, dur, body), i) in captions.iter().zip(named.iter()) {
        if body.text.trim().is_empty() {
            continue;
        }
        let end = at.saturating_add(*dur);
        let _ = writeln!(
            doc,
            "Dialogue: 0,{},{},{},{},0,0,0,,{}",
            ass_time(*at, fps),
            ass_time(end, fps),
            table[*i].0,
            n,
            escape_text(&body.text)
        );
        n += 1;
    }

    std::fs::write(out, doc)?;
    Ok(out.to_path_buf())
}

/// Every distinct style referenced, paired with the name it is filed under in
/// `[V4+ Styles]`, plus the table index each caption resolves to.
///
/// A style used more than once gets one row and one name; a style used by
/// nothing never gets a row. The name and the index come out of the same pass
/// that builds the rows, so a `Dialogue` cannot name a style that has no row,
/// and two distinct styles cannot end up under one name.
fn style_table(
    captions: &[(Frame, Frame, CaptionBody)],
) -> (Vec<(String, CaptionStyle)>, Vec<usize>) {
    let mut out: Vec<(String, CaptionStyle)> = Vec::new();
    let mut named: Vec<usize> = Vec::with_capacity(captions.len());
    for (_, _, body) in captions {
        let s = body.style.clone().unwrap_or_default();
        let i = match out.iter().position(|(_, e)| *e == s) {
            Some(i) => i,
            None => {
                out.push((style_name(out.len()), s));
                out.len() - 1
            }
        };
        named.push(i);
    }
    if out.is_empty() {
        out.push((style_name(0), CaptionStyle::default()));
    }
    (out, named)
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
        let at1080 = style_line("flcap0", &s, 1080);
        let at720 = style_line("flcap0", &s, 720);
        assert!(at1080.contains(",64,"), "got {at1080}");
        assert!(
            at720.contains(",43,"),
            "64px at 1080p is ~43px at 720p: {at720}"
        );
        assert!(at1080.starts_with("Style: flcap0,"), "got {at1080}");
    }

    // ------------------------------------------------------------- helpers
    //
    // The tests below read the ASS file back and check what a `Dialogue` line
    // actually resolves to, because that is the only thing libass acts on. A
    // check that stops at "the styles section has two rows" passes on the very
    // file that renders the whole film in one style.

    const AMBER: &str = "#e8a33d";
    const WHITE: &str = "#f2f4f7";
    const BOX: &str = "#0d0f12b0";

    /// The two-voice style from a real film: 46px amber quote captions on a
    /// dark box, against 42px white narration.
    fn quote_style() -> CaptionStyle {
        CaptionStyle {
            font_size: Some(46),
            color: Some(AMBER.into()),
            back_color: Some(BOX.into()),
            ..Default::default()
        }
    }

    fn narration_style() -> CaptionStyle {
        CaptionStyle {
            font_size: Some(42),
            color: Some(WHITE.into()),
            ..Default::default()
        }
    }

    fn cap(at: i64, text: &str, style: Option<CaptionStyle>) -> (Frame, Frame, CaptionBody) {
        (
            Frame(at),
            Frame(48),
            CaptionBody {
                text: text.into(),
                style,
            },
        )
    }

    /// Write an ASS file for these captions and read it back. `tag` keeps
    /// parallel tests off each other's file.
    fn ass_for(tag: &str, caps: &[(Frame, Frame, CaptionBody)]) -> String {
        let dir = std::env::temp_dir().join("film-lang-ass-test");
        let _ = std::fs::create_dir_all(&dir);
        let out = dir.join(format!("{tag}.ass"));
        write_ass(caps, Fps { num: 24, den: 1 }, 1920, 1080, &out).unwrap();
        let text = std::fs::read_to_string(&out).unwrap();
        let _ = std::fs::remove_file(&out);
        text
    }

    /// `[V4+ Styles]` rows, keyword stripped, as fields.
    /// `0` Name, `2` Fontsize, `3` PrimaryColour, `6` BackColour, `15` BorderStyle.
    fn style_rows(ass: &str) -> Vec<Vec<&str>> {
        ass.lines()
            .filter_map(|l| l.strip_prefix("Style: "))
            .map(|l| l.split(',').collect())
            .collect()
    }

    /// `Dialogue` rows, keyword stripped, as fields.
    /// `3` Style, `9` Text.
    fn dialogue_rows(ass: &str) -> Vec<Vec<&str>> {
        ass.lines()
            .filter_map(|l| l.strip_prefix("Dialogue: "))
            .map(|l| l.split(',').collect())
            .collect()
    }

    /// The style row a caption showing `text` ends up wearing.
    ///
    /// Panics if the caption has no dialogue line or if its style name is not
    /// one the file defines — the latter is the case that silently degrades to
    /// libass's own `Default` instead of the look the film asked for.
    fn row_for<'a>(
        rows: &'a [Vec<&'a str>],
        dialogues: &[Vec<&'a str>],
        text: &str,
    ) -> &'a Vec<&'a str> {
        let d = dialogues
            .iter()
            .find(|d| d[9] == text)
            .unwrap_or_else(|| panic!("no caption says {text:?}"));
        rows.iter().find(|f| f[0] == d[3]).unwrap_or_else(|| {
            panic!(
                "{text:?} names style {:?}, which no Style row defines",
                d[3]
            )
        })
    }

    // --------------------------------------------------- the regression itself

    #[test]
    fn every_caption_wears_the_style_it_asked_for() {
        let ass = ass_for(
            "per-caption",
            &[
                cap(0, "画外音", Some(narration_style())),
                cap(60, "逐字原话", Some(quote_style())),
                cap(120, "还是画外音", Some(narration_style())),
            ],
        );
        let rows = style_rows(&ass);
        let dialogues = dialogue_rows(&ass);
        assert_eq!(rows.len(), 2, "two distinct styles -> two rows: {rows:?}");
        assert_eq!(dialogues.len(), 3, "got {dialogues:?}");

        // The name each colour ends up filed under, read out of the file rather
        // than assumed from how the names were generated.
        let name_of = |hex: &str| -> String {
            let want = ass_color(hex, "#FFFFFF");
            rows.iter()
                .find(|f| f[3] == want)
                .map(|f| f[0].to_string())
                .unwrap_or_else(|| panic!("no row has PrimaryColour {want}: {rows:?}"))
        };
        let amber_name = name_of(AMBER);
        let white_name = name_of(WHITE);
        assert_ne!(
            amber_name, white_name,
            "the two voices must be filed under different names: {rows:?}"
        );

        let amber_row = row_for(&rows, &dialogues, "逐字原话");
        assert_eq!(amber_row[3], ass_color(AMBER, "#FFFFFF"), "{amber_row:?}");
        assert_eq!(
            amber_row[2], "46",
            "the 46px request is lost: {amber_row:?}"
        );
        assert_eq!(amber_row[6], ass_color(BOX, "#00000000"), "{amber_row:?}");

        for text in ["画外音", "还是画外音"] {
            let white_row = row_for(&rows, &dialogues, text);
            assert_eq!(
                white_row[3],
                ass_color(WHITE, "#FFFFFF"),
                "{text:?} was given the quote style: {white_row:?}"
            );
            assert_eq!(white_row[2], "42", "{text:?} lost its size: {white_row:?}");
            assert_eq!(
                white_row[0], white_name,
                "{text:?} should reference {white_name}"
            );
        }
    }

    #[test]
    fn distinct_styles_never_share_a_name() {
        let ass = ass_for(
            "unique-names",
            &[
                cap(0, "a", Some(narration_style())),
                cap(60, "b", Some(quote_style())),
                cap(120, "c", Some(narration_style())),
                cap(180, "d", Some(quote_style())),
                cap(
                    240,
                    "e",
                    Some(CaptionStyle {
                        font: Some("Source Han Serif SC".into()),
                        ..Default::default()
                    }),
                ),
                cap(
                    300,
                    "f",
                    Some(CaptionStyle {
                        position: CaptionPosition::Top,
                        ..Default::default()
                    }),
                ),
            ],
        );
        let rows = style_rows(&ass);
        let dialogues = dialogue_rows(&ass);
        assert_eq!(rows.len(), 4, "four distinct styles -> four rows: {rows:?}");

        let mut names: Vec<&str> = rows.iter().map(|f| f[0]).collect();
        let distinct = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(
            names.len(),
            distinct,
            "two distinct styles are filed under one name: {rows:?}"
        );
        assert!(
            !names.contains(&"Default"),
            "generated names must not shadow libass's fallback: {rows:?}"
        );
        for name in &names {
            assert!(
                !name.contains(','),
                "a name with a comma breaks the row: {name}"
            );
        }
        // Every caption still resolves to a row, including the reused styles.
        for text in ["a", "b", "c", "d", "e", "f"] {
            let _ = row_for(&rows, &dialogues, text);
        }
        assert_eq!(
            row_for(&rows, &dialogues, "a")[0],
            row_for(&rows, &dialogues, "c")[0],
            "the same style twice should be one row, referenced twice"
        );
    }

    #[test]
    fn a_caption_with_no_style_lands_on_the_default_row() {
        let ass = ass_for(
            "no-style",
            &[
                cap(0, "没有样式", None),
                cap(60, "显式默认", Some(CaptionStyle::default())),
                cap(120, "原话", Some(quote_style())),
            ],
        );
        let rows = style_rows(&ass);
        let dialogues = dialogue_rows(&ass);
        assert_eq!(
            rows.len(),
            2,
            "`None` and an explicit default are the same style: {rows:?}"
        );

        let plain = row_for(&rows, &dialogues, "没有样式");
        assert_eq!(
            row_for(&rows, &dialogues, "显式默认")[0],
            plain[0],
            "both spellings of the default should share one row"
        );
        assert_eq!(plain[1], "Noto Sans CJK SC", "{plain:?}");
        assert_eq!(plain[2], "64", "{plain:?}");
        assert_eq!(plain[3], "&H00FFFFFF", "{plain:?}");
        assert_ne!(
            plain[0],
            row_for(&rows, &dialogues, "原话")[0],
            "the default and the quote style are different styles"
        );
    }

    #[test]
    fn border_style_is_a_box_only_when_a_back_colour_is_visible() {
        let transparent_back = CaptionStyle {
            back_color: Some("#00000000".into()),
            ..Default::default()
        };
        let ass = ass_for(
            "border",
            &[
                cap(0, "带底框", Some(quote_style())),
                cap(60, "没有底框", Some(narration_style())),
                cap(120, "透明底框", Some(transparent_back)),
            ],
        );
        let rows = style_rows(&ass);
        let dialogues = dialogue_rows(&ass);
        assert_eq!(rows.len(), 3, "got {rows:?}");

        let boxed = row_for(&rows, &dialogues, "带底框");
        assert_eq!(
            boxed[15], "3",
            "BackColour is only drawn under BorderStyle 3: {boxed:?}"
        );
        assert_eq!(boxed[6], ass_color(BOX, "#00000000"), "{boxed:?}");

        assert_eq!(
            row_for(&rows, &dialogues, "没有底框")[15],
            "1",
            "no back_color keeps outline + shadow"
        );
        assert_eq!(
            row_for(&rows, &dialogues, "透明底框")[15],
            "1",
            "a fully transparent back_color is not a background: {rows:?}"
        );
    }

    // ------------------------------------------------------------- structure

    #[test]
    fn writes_a_well_formed_ass() {
        let dir = std::env::temp_dir().join("film-lang-ass-test");
        let _ = std::fs::create_dir_all(&dir);
        let out = dir.join("well-formed.ass");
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
        assert!(text.contains("[V4+ Styles]"));
        assert!(text.contains("[Events]"));
        assert!(text.contains("Dialogue: 0,0:00:00.00,0:00:02.00"));
        assert!(text.contains("第一行"), "CJK must survive verbatim");
        // The one style the file defines is the one the caption references.
        let rows = style_rows(&text);
        let dialogues = dialogue_rows(&text);
        assert_eq!(rows.len(), 1);
        assert_eq!(dialogues[0][3], rows[0][0], "got {rows:?} / {dialogues:?}");
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn every_generated_name_is_legal_for_ass() {
        for i in 0..8 {
            let name = style_name(i);
            assert!(!name.is_empty());
            assert!(!name.contains(','), "comma splits the row: {name}");
            assert!(!name.contains(char::is_whitespace), "whitespace: {name}");
            assert!(!name.eq_ignore_ascii_case("default"), "{name}");
        }
        assert_ne!(style_name(0), style_name(1));
    }

    #[test]
    fn a_style_table_never_repeats_a_name_or_a_row() {
        let caps = vec![
            cap(0, "a", Some(narration_style())),
            cap(60, "b", Some(quote_style())),
            cap(120, "c", Some(narration_style())),
            cap(180, " ", Some(quote_style())), // blank text: still a style
        ];
        let (table, named) = style_table(&caps);
        assert_eq!(table.len(), 2, "{table:?}");
        assert_eq!(named, vec![0, 1, 0, 1], "each caption gets its own row");
        assert_ne!(table[0].0, table[1].0);
        assert_eq!(table[0].1, narration_style());
        assert_eq!(table[1].1, quote_style());
    }

    #[test]
    fn a_film_with_no_captions_still_declares_one_style() {
        let (table, named) = style_table(&[]);
        assert_eq!(table.len(), 1);
        assert!(named.is_empty());
        assert_eq!(table[0].0, style_name(0));
    }
}
