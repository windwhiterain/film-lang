//! Captions: the four rules the old ASS writer was built around.
//!
//! All four encode bugs that were found once already. The point of pinning them
//! here is that they are all *silent* — a caption with a wrong alpha is a
//! caption that is not there, a caption in the wrong style is a caption in the
//! last style written, a caption with an unescaped `{` is a caption that stops
//! halfway through its own text — and none of them raises anything a gate would
//! notice.
//!
//! The pixels are a separate matter, and they are pinned in
//! `tests/caption_pixels.rs`: what is pinned here is the **document**, which is
//! the complete statement of what libass will be asked to draw, the **frame
//! arithmetic** that decides which frames a caption covers, the **window
//! arithmetic** that rebases those frames onto a range render's origin, and the
//! **command line** that asks for an overlay rather than for a picture. See
//! `captions::rasteriser` for the compositor side.

mod support;

use std::path::Path;

use film_exec::ExecError;
use film_exec::captions::rasteriser::{Rasteriser, Window, raster_args};
use film_exec::captions::{
    CaptionCue, Captions, alignment, alpha_of, ass_color, ass_time, document, escape_text,
    parse_rgba, style_line, style_name, style_table, window_cues,
};
use film_ir::{CaptionBody, CaptionPosition, CaptionStyle, Fps, Frame, TrackKind};
use support::{expect_error, fps, track};

fn fps24() -> Fps {
    fps("24")
}

const AMBER: &str = "#e8a33d";
const WHITE: &str = "#f2f4f7";
const BOX: &str = "#0d0f12b0";

/// The two-voice style from a real film: 46px amber quote captions on a dark
/// box, against 42px white narration.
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

fn cue(at: i64, len: i64, text: &str, style: Option<CaptionStyle>) -> CaptionCue {
    CaptionCue {
        clip_id: format!("c{at}"),
        at: Frame(at),
        len: Frame(len),
        style: style.unwrap_or_default(),
        text: text.to_string(),
    }
}

fn doc(cues: Vec<CaptionCue>) -> String {
    document(
        &[Captions {
            track_id: "S1".into(),
            cues,
        }],
        fps24(),
        1920,
        1080,
    )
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
/// `1` Start, `2` End, `3` Style, `9` Text.
fn dialogue_rows(ass: &str) -> Vec<Vec<&str>> {
    ass.lines()
        .filter_map(|l| l.strip_prefix("Dialogue: "))
        .map(|l| l.split(',').collect())
        .collect()
}

/// The style row a caption saying `text` ends up wearing.
///
/// Panics if the caption has no dialogue line or if its style name is not one
/// the file defines — the latter is the case that silently degrades to libass's
/// own `Default` instead of the look the film asked for.
fn row_for<'a>(
    rows: &'a [Vec<&'a str>],
    dialogues: &[Vec<&'a str>],
    text: &str,
) -> &'a Vec<&'a str> {
    let d = dialogues
        .iter()
        .find(|d| d[9] == text)
        .unwrap_or_else(|| panic!("no caption says {text:?}"));
    rows.iter()
        .find(|f| f[0] == d[3])
        .unwrap_or_else(|| panic!("{text:?} names style {:?}, which no row defines", d[3]))
}

// ------------------------------------------- regression 1: distinct styles

#[test]
fn every_caption_wears_the_style_it_asked_for() {
    // The failure this pins: the style table and the `Dialogue` references were
    // once both hardcoded to `Default`, and libass resolves a style by name — so
    // every caption in the film rendered in the last style that was written.
    let ass = doc(vec![
        cue(0, 48, "画外音", Some(narration_style())),
        cue(60, 48, "逐字原话", Some(quote_style())),
        cue(120, 48, "还是画外音", Some(narration_style())),
    ]);
    let rows = style_rows(&ass);
    let dialogues = dialogue_rows(&ass);
    assert_eq!(rows.len(), 2, "two distinct styles -> two rows: {rows:?}");
    assert_eq!(dialogues.len(), 3, "got {dialogues:?}");

    // The name each colour ends up filed under, read out of the file rather than
    // assumed from how the names were generated.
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
            "{text:?} should name {white_name}"
        );
    }
}

#[test]
fn distinct_styles_never_share_a_name_and_none_is_called_default() {
    let ass = doc(vec![
        cue(0, 48, "a", Some(narration_style())),
        cue(60, 48, "b", Some(quote_style())),
        cue(120, 48, "c", Some(narration_style())),
        cue(180, 48, "d", Some(quote_style())),
        cue(
            240,
            48,
            "e",
            Some(CaptionStyle {
                font: Some("Source Han Serif SC".into()),
                ..Default::default()
            }),
        ),
        cue(
            300,
            48,
            "f",
            Some(CaptionStyle {
                position: CaptionPosition::Top,
                ..Default::default()
            }),
        ),
    ]);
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
        "a generated name must not shadow libass's own fallback: {rows:?}"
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
        "the same style twice is one row, referenced twice"
    );
}

#[test]
fn a_caption_with_no_style_lands_on_the_same_row_as_an_explicit_default() {
    // `None` and an explicit default are the same look, so filing them under two
    // names would create a second row that looks identical to the first and
    // could be edited independently, which is a way to change one caption's
    // look and not the other's.
    let ass = doc(vec![
        cue(0, 48, "没有样式", None),
        cue(60, 48, "显式默认", Some(CaptionStyle::default())),
        cue(120, 48, "原话", Some(quote_style())),
    ]);
    let rows = style_rows(&ass);
    let dialogues = dialogue_rows(&ass);
    assert_eq!(
        rows.len(),
        2,
        "`None` and an explicit default are one style: {rows:?}"
    );
    assert_eq!(
        row_for(&rows, &dialogues, "没有样式")[0],
        row_for(&rows, &dialogues, "显式默认")[0]
    );
}

#[test]
fn a_style_table_with_no_cue_still_names_a_row_rather_than_saying_default() {
    // An empty table would make every `Dialogue` reference dangle, and libass
    // would fall back to *its* Default — which is not a look this project chose.
    let (table, named) = style_table(&[]);
    assert_eq!(table.len(), 1);
    assert_ne!(table[0].0, "Default");
    assert!(named.is_empty());
    assert_eq!(table[0].0, style_name(0));
}

// ------------------------------- regression 2: BorderStyle follows the alpha

#[test]
fn a_back_colour_with_alpha_draws_a_box_and_one_without_does_not() {
    // `BorderStyle` 3 = opaque box, which draws `BackColour`. 1 = outline + drop
    // shadow, which never does. A style that asks for a visible background only
    // ever gets one under 3 — otherwise `back_color` is written to the file and
    // then ignored, which is how the quote captions lost their box while the
    // field still looked correctly filled in.
    let ass = doc(vec![
        cue(0, 48, "boxed", Some(quote_style())),
        cue(60, 48, "plain", Some(narration_style())),
    ]);
    let rows = style_rows(&ass);
    let dialogues = dialogue_rows(&ass);

    let boxed = row_for(&rows, &dialogues, "boxed");
    assert_eq!(
        boxed[15], "3",
        "an alpha of 0xB0 is a visible background: {boxed:?}"
    );
    assert_eq!(
        boxed[6],
        ass_color(BOX, "#00000000"),
        "the colour is there too"
    );

    let plain = row_for(&rows, &dialogues, "plain");
    assert_eq!(plain[15], "1", "no back colour means no box: {plain:?}");
}

#[test]
fn the_border_style_follows_the_alpha_byte_and_nothing_else() {
    // The condition is *specifically* "the alpha byte is non-zero", and each
    // half of that is a real edge. `AA = 00` is the one value that means "no
    // visible background"; every other value is a background a viewer can see.
    for (hex, want) in [
        ("#00000000", "1"), // transparent
        ("#000000ff", "3"), // opaque
        ("#00000001", "3"), // one unit of alpha is still a background
        ("#000000b0", "3"),
    ] {
        let style = CaptionStyle {
            back_color: Some(hex.into()),
            ..Default::default()
        };
        let line = style_line("flcap0", &style, 1080);
        let got = line.split(',').nth(15).expect("a BorderStyle field");
        assert_eq!(
            got, want,
            "back colour {hex} -> BorderStyle {got}, wanted {want}"
        );
    }
    // And with no back colour at all, the same answer as a transparent one.
    let line = style_line("flcap0", &CaptionStyle::default(), 1080);
    assert_eq!(line.split(',').nth(15), Some("1"), "{line}");
    assert_eq!(alpha_of(None), 0, "no back colour is no background");
    assert_eq!(
        alpha_of(Some("#000000")),
        255,
        "a 6-digit colour carries no alpha byte and means opaque, which is a \
         background: #000000 is opaque black, not 'no colour'"
    );
    assert_eq!(alpha_of(Some("#000000ff")), 255);
}

#[test]
fn an_unparseable_back_colour_is_treated_as_no_background() {
    // A colour nobody can read is not a background to draw, and guessing that it
    // is one produces a black box where the document asked for nothing.
    let style = CaptionStyle {
        back_color: Some("not-a-colour".into()),
        ..Default::default()
    };
    assert_eq!(alpha_of(style.back_color.as_deref()), 0);
    let line = style_line("flcap0", &style, 1080);
    assert_eq!(line.split(',').nth(15), Some("1"), "{line}");
}

// ---------------------------- regression 3: BGR with an inverted alpha byte

#[test]
fn ass_colour_is_bgr_with_its_alpha_inverted() {
    // Getting the inversion wrong yields fully transparent captions, which looks
    // like "subtitles do not render" rather than like a colour bug.
    assert_eq!(ass_color("#FFFFFF", "#FFFFFF"), "&H00FFFFFF");
    assert_eq!(ass_color("#000000", "#000000"), "&H00000000");
    // Red #FF0000 -> BGR 00 00 FF: the channels are reversed, not the alpha.
    assert_eq!(ass_color("#FF0000", "#FF0000"), "&H000000FF");
    assert_eq!(ass_color("#00FF00", "#00FF00"), "&H0000FF00");
    assert_eq!(ass_color("#0000FF", "#0000FF"), "&H00FF0000");
}

#[test]
fn the_alpha_byte_is_inverted_the_way_ass_expects() {
    // The IR's alpha byte is **opacity**: `FF` opaque, `00` transparent. ASS's is
    // **transparency**: `00` opaque, `FF` transparent. So the two are opposite and
    // the conversion is `255 - a`. Passing `a` straight through swaps them, and
    // every caption in the film is fully transparent — which reads as "subtitles
    // do not render" rather than as a colour bug.
    assert_eq!(&ass_color("#FFFFFFFF", "#FFFFFF")[..4], "&H00", "opaque");
    assert_eq!(
        &ass_color("#FFFFFF00", "#FFFFFF")[..4],
        "&HFF",
        "transparent"
    );
    assert_eq!(&ass_color("#FFFFFF80", "#FFFFFF")[..4], "&H7F", "half");
    // ...and the same inversion applies to every channel slot, not just the last.
    assert_eq!(ass_color("#11223344", "#FFFFFF"), "&HBB332211");
}

#[test]
fn an_unparseable_colour_falls_back_to_the_default() {
    assert_eq!(ass_color("not-a-colour", "#FFFFFF"), "&H00FFFFFF");
    assert_eq!(ass_color("#GGGGGG", "#FF0000"), "&H000000FF");
    assert_eq!(ass_color("", ""), "&H00FFFFFF", "nothing readable is white");
    assert_eq!(parse_rgba("#abc"), None, "three digits is not a colour");
    assert_eq!(parse_rgba("#aabbcc"), Some((0xaa, 0xbb, 0xcc, 255)));
}

#[test]
fn cjk_text_survives_verbatim_with_the_alpha_inversion_applied() {
    // The two halves together, on the text a real film has: CJK is not escaped
    // into nothing, and the colour the row carries is the inverted one.
    let text = "画外音：这是一个测试。";
    let ass = doc(vec![cue(0, 48, text, Some(narration_style()))]);
    let rows = style_rows(&ass);
    let dialogues = dialogue_rows(&ass);

    assert_eq!(dialogues[0][9], text, "the text must survive byte for byte");
    let row = row_for(&rows, &dialogues, text);
    assert_eq!(row[3], ass_color(WHITE, "#FFFFFF"), "{row:?}");
    assert_eq!(row[0], style_name(0));
    // The font must be one that can actually draw it, which is why the default
    // is a CJK face rather than a Latin one.
    assert!(
        row[1].contains("CJK") || row[1].contains("Sans"),
        "the default font should be able to draw the text: {row:?}"
    );
}

// ------------------------------------------- regression 4: text escaping

#[test]
fn braces_and_backslashes_are_escaped_so_a_caption_does_not_eat_itself() {
    // An unescaped `{` opens an override block and eats the rest of the line, so
    // a caption containing one is silently truncated at that point.
    assert_eq!(escape_text("a{b}c"), "a\\{b\\}c");
    assert_eq!(escape_text("back\\slash"), "back\\\\slash");
    assert_eq!(escape_text("line1\nline2"), "line1\\Nline2");
    assert_eq!(escape_text("crlf\r\nhere"), "crlf\\Nhere");
    // And CJK plus a brace, which is what the escaping is actually for.
    assert_eq!(escape_text("说{这个}"), "说\\{这个\\}");

    let ass = doc(vec![cue(0, 48, "说{这个}", Some(narration_style()))]);
    let dialogues = dialogue_rows(&ass);
    assert_eq!(dialogues[0][9], "说\\{这个\\}");
}

#[test]
fn a_comma_in_a_font_name_would_break_the_row_which_is_why_one_is_a_bad_ask() {
    // ASS rows are comma-separated and unescaped, so a font name containing a
    // comma shifts every field after it. This is a property of the format, not
    // something this writer can quote its way out of, and the test is here to say
    // so: the `BorderStyle` a reader looks for stops being the `BorderStyle`.
    let with_comma = style_line(
        "flcap0",
        &CaptionStyle {
            font: Some("A, B".into()),
            ..Default::default()
        },
        1080,
    );
    let clean = style_line("flcap0", &CaptionStyle::default(), 1080);
    let split = |l: &str| l.trim_start_matches("Style: ").split(',').count();
    assert_eq!(split(&clean), 23, "the fields in the Format: line above");
    assert_eq!(
        split(&with_comma),
        24,
        "a comma in a font name adds a field: {with_comma}"
    );
}

// ------------------------------------------------- the frame arithmetic

#[test]
fn a_caption_straddling_a_frame_boundary_lands_on_the_frames_it_should() {
    // The other half of the time-window logic: `[at, at + len)`. A caption at
    // frame 60 for 24 frames is on screen at 60 and 83 and **not** at 84, which
    // is what makes two back-to-back captions hand over without a one-frame
    // double exposure or a one-frame gap.
    let c = cue(60, 24, "x", None);
    assert!(!c.alive_at(Frame(59)), "one frame early");
    assert!(c.alive_at(Frame(60)), "its first frame");
    assert!(c.alive_at(Frame(83)), "its last frame");
    assert!(!c.alive_at(Frame(84)), "one frame late");

    let on: Vec<i64> = (55..90).filter(|f| c.alive_at(Frame(*f))).collect();
    assert_eq!(on, (60..84).collect::<Vec<_>>(), "exactly 24 frames");

    // Two that meet exactly: no frame is drawn twice and no frame is dropped.
    let a = cue(0, 24, "a", None);
    let b = cue(24, 24, "b", None);
    let both: Vec<i64> = (0..48)
        .filter(|f| a.alive_at(Frame(*f)) && b.alive_at(Frame(*f)))
        .collect();
    assert!(
        both.is_empty(),
        "a back-to-back pair shares no frame: {both:?}"
    );
    let neither: Vec<i64> = (0..48)
        .filter(|f| !a.alive_at(Frame(*f)) && !b.alive_at(Frame(*f)))
        .collect();
    assert!(
        neither.is_empty(),
        "and leaves no frame uncovered: {neither:?}"
    );
}

#[test]
fn the_offset_is_applied_in_frames_before_the_centisecond_conversion() {
    // ASS stores centiseconds, which are coarser than a frame. Rounding once at
    // the end is correct; converting, shifting and rounding again would place a
    // caption up to half a centisecond early — 2.1 frames at 24 fps, and at the
    // boundary between two captions a visible one-frame flash.
    let f = Fps { num: 25, den: 1 };
    assert_eq!(ass_time(Frame(0), f), "0:00:00.00");
    assert_eq!(ass_time(Frame(25), f), "0:00:01.00");
    assert_eq!(ass_time(Frame(25 * 61), f), "0:01:01.00");
    assert_eq!(ass_time(Frame(25 * 3600), f), "1:00:00.00");

    // 24 fps: frame 12 is exactly half a second, and lands on .50, not .49.
    assert_eq!(ass_time(Frame(12), fps24()), "0:00:00.50");
    // A frame that is not a whole number of centiseconds rounds once.
    assert_eq!(ass_time(Frame(1), fps24()), "0:00:00.04");

    // The document carries the same numbers, so a caption's on-screen span is
    // the one the ledger would compute and not a second opinion about it.
    let ass = doc(vec![cue(60, 24, "x", None)]);
    let d = &dialogue_rows(&ass)[0];
    assert_eq!(d[1], ass_time(Frame(60), fps24()));
    assert_eq!(d[2], ass_time(Frame(84), fps24()));
    assert_eq!(d[1], "0:00:02.50");
    assert_eq!(d[2], "0:00:03.50");
}

#[test]
fn a_cue_reaches_the_plan_from_a_caption_track_and_from_nowhere_else() {
    // Both refusals this replaced said "captions are Phase 6". A cue is now a
    // value in the plan: it round-trips through JSON, so an agent auditing
    // `--plan-only` sees the text and the frames before anything is drawn.
    use film_exec::Plan;

    let caption_clip = |id: &str, at: i64, src_in: i64, src_out: i64, text: &str| film_ir::Clip {
        id: id.into(),
        asset: String::new(),
        src_in: Frame(src_in),
        src_out: Frame(src_out),
        at: Frame(at),
        speed: 1.0,
        speed_curve: None,
        opacity: 1.0,
        blend: film_ir::BlendMode::Normal,
        grade: None,
        pivot: None,
        transition_in: None,
        filters: Vec::new(),
        caption: Some(CaptionBody {
            text: text.into(),
            style: None,
        }),
        intent: None,
        evidence: None,
    };

    let mut film = support::film_one_asset(
        "cap",
        fps24(),
        64,
        64,
        "src.mkv",
        fps24(),
        vec![
            track(
                "V1",
                TrackKind::Video,
                vec![support::clip("v1", "a", 0, 48, 0)],
            ),
            track(
                "S1",
                TrackKind::Caption,
                vec![caption_clip("s1", 10, 0, 24, "画外音")],
            ),
        ],
    );
    film.assets[0].media.has_audio = Some(false);

    let plan = Plan::compile(&film).expect("a film with a caption track compiles");
    assert_eq!(plan.captions.len(), 1, "the caption track is not refused");
    assert_eq!(plan.captions[0].track_id, "S1");
    assert_eq!(plan.captions[0].cues.len(), 1);
    assert_eq!(plan.captions[0].cues[0].at, Frame(10));
    assert_eq!(plan.captions[0].cues[0].len, Frame(24));
    assert_eq!(plan.captions[0].cues[0].text, "画外音");
    // A caption is not a layer: it has no picture and no z.
    assert_eq!(plan.layers.len(), 1);
    // The plan's own total is the picture's, not the caption's.
    assert_eq!(plan.total, Frame(48));

    // And it survives a round trip through JSON, which is the point of a plan.
    let json = serde_json::to_string(&plan).expect("a plan is serialisable");
    let back: Plan = serde_json::from_str(&json).expect("a plan round-trips");
    assert_eq!(back.captions, plan.captions);
}

#[test]
fn the_document_declares_the_canvas_as_its_play_resolution() {
    // Ported from the filtergraph renderer's `writes_a_well_formed_ass`.
    //
    // The style table and the `Dialogue` lines are pinned by the tests above,
    // which parse them back out of the document — so `[V4+ Styles]` and `[Events]`
    // are covered by consequence. `PlayResX` / `PlayResY` were not: they are a
    // header line, so nothing else in this file reads them.
    //
    // They are load-bearing. libass scales the whole document to `PlayRes`, so a
    // document that omits it is laid out against libass's own 384x288 default:
    // every caption is the wrong size, and every margin and alignment is a
    // fraction of the wrong canvas. The document still parses, still names a
    // style per cue, and still renders — just not where the film asked.
    let ass = doc(vec![cue(0, 48, "x", Some(narration_style()))]);

    for section in ["[Script Info]", "[V4+ Styles]", "[Events]"] {
        assert!(ass.contains(section), "the document has {section}:\n{ass}");
    }
    assert!(
        ass.contains("PlayResX: 1920") && ass.contains("PlayResY: 1080"),
        "the canvas is the play resolution, and it is the canvas the caller named:\n{ass}"
    );

    // The resolution follows the canvas rather than a constant, because a
    // quarter-size preview is the same document at a different size.
    let quarter = film_exec::captions::document(
        &[Captions {
            track_id: "S1".into(),
            cues: vec![cue(0, 48, "x", None)],
        }],
        fps24(),
        480,
        270,
    );
    assert!(
        quarter.contains("PlayResX: 480") && quarter.contains("PlayResY: 270"),
        "a 480x270 render declares 480x270:\n{quarter}"
    );
    assert!(
        !quarter.contains("PlayResX: 1920"),
        "and does not carry the full-size one over: {quarter}"
    );
}

#[test]
fn a_blank_caption_is_dropped_rather_than_written_as_an_empty_line() {
    // An empty `Dialogue` still occupies time in libass and still reserves a
    // line of vertical space, so it is not a no-op.
    let mut t = track("S1", TrackKind::Caption, Vec::new());
    t.clips = vec![film_ir::Clip {
        id: "s1".into(),
        asset: String::new(),
        src_in: Frame(0),
        src_out: Frame(24),
        at: Frame(0),
        speed: 1.0,
        speed_curve: None,
        opacity: 1.0,
        blend: film_ir::BlendMode::Normal,
        grade: None,
        pivot: None,
        transition_in: None,
        filters: Vec::new(),
        caption: Some(CaptionBody {
            text: "   \n  ".into(),
            style: None,
        }),
        intent: None,
        evidence: None,
    }];
    let cues = film_exec::captions::cues(&t, fps24()).expect("a caption track compiles");
    assert!(
        cues.is_empty(),
        "a blank caption is not a caption: {cues:?}"
    );
}

#[test]
fn font_size_scales_with_the_frame_height() {
    // A caption legible at 1080p is unreadable at 720p, and the safe-area gate
    // is downstream of this.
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

#[test]
fn alignment_maps_to_ass_codes() {
    assert_eq!(alignment(CaptionPosition::Bottom), 2);
    assert_eq!(alignment(CaptionPosition::Middle), 5);
    assert_eq!(alignment(CaptionPosition::Top), 8);
}

// ------------------------------------- the window arithmetic, before the pixels

#[test]
fn a_window_rebases_its_cues_so_a_caption_is_not_drawn_a_frames_early() {
    // The half of the offset that is pure arithmetic, pinned before any pixel
    // exists. `frame_origin` is the whole reason this function is here: a preview
    // of `[60, 84)` is handed a caption at frame 60, and if the document said
    // `0:00:02.50` the caption would land on the window's *last* frame instead of
    // its first — the right number of frames with the text in the wrong place.
    let track = Captions {
        track_id: "S1".into(),
        cues: vec![
            cue(0, 24, "before the window", None),
            cue(60, 24, "in the window", None),
            cue(96, 24, "after the window", None),
            cue(84, 24, "straddles the end", None),
        ],
    };
    let window = window_cues(std::slice::from_ref(&track), Frame(60)..Frame(96));

    assert_eq!(window.len(), 1, "one track: {window:?}");
    let texts: Vec<&str> = window[0].cues.iter().map(|c| c.text.as_str()).collect();
    assert_eq!(
        texts,
        vec!["in the window", "straddles the end"],
        "a cue before the window is not drawn and one after it is not drawn: {texts:?}"
    );

    // Rebased to frame 0, in frames, and the rounding happens once inside
    // `document` — so the `Dialogue` says `0:00:00.00`, not `0:00:02.50`.
    assert_eq!(window[0].cues[0].at, Frame(0));
    assert_eq!(window[0].cues[0].len, Frame(24));
    let rebased = document(&window, fps24(), 320, 240);
    let dialogues = dialogue_rows(&rebased);
    assert_eq!(dialogues[0][1], "0:00:00.00", "{dialogues:?}");
    assert_eq!(dialogues[0][2], "0:00:01.00", "{dialogues:?}");

    // The cue that straddles the window's end is cut to the window, not dropped
    // and not allowed to overrun: overlay frame `n` is timeline frame `60 + n`,
    // so a cue running to 124 would draw overlays for frames nobody composites.
    assert_eq!(window[0].cues[1].at, Frame(24));
    assert_eq!(window[0].cues[1].len, Frame(12));
    let straddle = dialogue_rows(&rebased);
    assert_eq!(straddle[1][1], "0:00:01.00", "{straddle:?}");
    assert_eq!(straddle[1][2], "0:00:01.50", "{straddle:?}");

    // A window no cue lands on opens no rasteriser at all, which is what makes a
    // preview before the film's first caption cost nothing.
    assert!(
        window_cues(&[track], Frame(24)..Frame(48)).is_empty(),
        "the window falls between the first cue and the second"
    );
}

#[test]
fn the_command_line_asks_for_an_overlay_and_not_for_a_picture() {
    // Two options here are the difference between a caption and an opaque black
    // rectangle, and FFmpeg defaults *both* of them the wrong way, silently and
    // with exit code 0:
    //
    // * `alpha=1` — the `ass` filter does not process the alpha channel unless
    //   asked.
    // * `format=rgba` **on the source** — libass only produces an alpha channel
    //   if the frames it is handed carry one, and this has to sit in the input
    //   filtergraph rather than in `-vf`, where the graph's own format
    //   negotiation drops the alpha again.
    let args = raster_args(
        Window {
            fps: fps24(),
            width: 320,
            height: 240,
            origin: Frame(0),
            count: Frame(48),
        },
        "7-0.ass",
    );
    let filter = args
        .iter()
        .position(|a| a == "-vf")
        .map(|i| args[i + 1].as_str())
        .expect("a filter chain");
    assert_eq!(filter, "ass=filename=7-0.ass:alpha=1", "{filter}");

    let source = args
        .iter()
        .position(|a| a == "-i")
        .map(|i| args[i + 1].as_str())
        .expect("a source");
    assert!(
        source.ends_with(",format=rgba"),
        "the source must carry alpha: {source}"
    );
    assert!(source.contains("s=320x240"), "{source}");
    assert!(source.contains("r=24"), "{source}");

    // The window's length, so the subprocess finishes on its own and cannot draw
    // overlays for frames the compositor never asks for.
    let frames = args
        .iter()
        .position(|a| a == "-frames:v")
        .map(|i| args[i + 1].as_str());
    assert_eq!(frames, Some("48"), "{args:?}");
    assert_eq!(args.last().map(String::as_str), Some("pipe:1"));
}

#[test]
fn a_rasteriser_that_cannot_draw_a_frame_is_an_error_rather_than_a_missing_caption() {
    // The project's rule is that unimplemented means error. A caption that
    // quietly does not appear is indistinguishable from a caption that was never
    // in the cut, which is worse than a refused render — and FFmpeg exits 0 on
    // precisely this case, so nothing downstream would notice a short pipe.
    let mut raster = Rasteriser::open(
        Window {
            fps: fps24(),
            width: 8,
            height: 8,
            origin: Frame(0),
            count: Frame(2),
        },
        &[Captions {
            track_id: "S1".into(),
            cues: vec![cue(0, 8, "x", None)],
        }],
        Path::new("."),
    )
    .expect("ffmpeg carries libass on this machine");
    let err = expect_error(raster.overlay_at(Frame(7)));
    let text = err.to_string();
    assert!(
        matches!(err, ExecError::CaptionOverlayShort { .. }),
        "{err:?}"
    );
    assert!(text.contains("caption rasteriser"), "{text}");

    // And the same rule in the other direction: an empty window is not something
    // to start a subprocess for.
    let err = expect_error(Rasteriser::open(
        Window {
            fps: fps24(),
            width: 8,
            height: 8,
            origin: Frame(0),
            count: Frame(0),
        },
        &[],
        Path::new("."),
    ));
    assert!(
        matches!(err, ExecError::CaptionOverlayShort { .. }),
        "{err:?}"
    );
}
