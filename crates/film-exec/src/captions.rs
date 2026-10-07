//! Captions: the IR's text, resolved into cues and an ASS document.
//!
//! # This is a port, not a rewrite
//!
//! Every rule in [`document`] was bought with a defect. The old file is
//! `crates/film-render/src/captions.rs` and it is the only implementation that
//! has ever worked, so its semantics are carried over verbatim rather than
//! re-derived — four of them encode bugs that were found once already and would
//! be found again, slowly, if they were re-thought:
//!
//! 1. **Style names are distinct and never `Default`.** libass resolves a
//!    `Dialogue` style *by name*, so filing two different styles under one name
//!    means the later row silently wins and the whole film renders in the last
//!    style that happened to be written. That is not a subtle degradation: it is
//!    every caption wearing the same look, which is exactly what happened once
//!    the table and the `Dialogue` references were both hardcoded to `Default`.
//!    The generated names cannot collide with anything a film can ask for
//!    (`CaptionStyle` carries no user name) and deliberately never spell
//!    `Default`, so a dangling reference falls back to *libass's* `Default`
//!    rather than inheriting some other caption's look.
//!
//! 2. **`BorderStyle 3` if and only if the back colour's alpha byte is
//!    non-zero.** ASS `BorderStyle` 1 draws an outline and a drop shadow and
//!    **never** draws `BackColour`; 3 draws an opaque box and does. A style that
//!    asks for a visible background therefore only ever gets one under 3 — under
//!    1 the `back_color` is written to the file and then ignored, which is how
//!    the quote captions lost their box while the field still looked correctly
//!    filled in. Under 3 the `Outline` field becomes the box padding, so
//!    outline width still reads.
//!
//! 3. **ASS colour is BGR with an *inverted* alpha byte.** `&HAABBGGRR`, where
//!    `AA = 255 - a`. Getting the inversion wrong yields fully transparent
//!    captions, which does not look like a colour bug at all — it looks like
//!    "subtitles do not render".
//!
//! 4. **`\`, `{` and `}` are escaped in caption text.** A literal `{` opens an
//!    override block and eats the rest of the line, so a caption containing one
//!    is silently truncated.
//!
//! # Offsets are applied in frames, before the centisecond conversion
//!
//! ASS stores time as centiseconds, and centiseconds are coarser than a frame at
//! any rate worth delivering on. The old code rounds once, at the very end; a
//! version that converted to centiseconds, shifted, and rounded again would
//! round a caption's position twice and place it up to half a centisecond early
//! — which at 24 fps is 2.1 frames, and at the boundary between two captions is
//! a visible one-frame flash. So the frame arithmetic happens first and the
//! rounding happens exactly once, on the way out.
//!
//! # Why the document is the unit
//!
//! The compositor needs *pixels*, and pixels need libass — see
//! [`rasteriser`]. What this module owns is everything above that line: which
//! cues exist, which frames each one covers, which style each one wears, and the
//! document those become. That is a complete, testable, auditable statement, and
//! it is the statement `--plan-only` publishes.

use std::fmt::Write as _;

use film_ir::{CaptionBody, CaptionPosition, CaptionStyle, Fps, Frame};
use serde::{Deserialize, Serialize};

use crate::ExecError;

/// One caption track's cues, in the order the track declares them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Captions {
    pub track_id: String,
    pub cues: Vec<CaptionCue>,
}

/// One caption, placed on the timeline.
///
/// `at` and `len` are the clip's own placement, taken from the IR and **not**
/// from a source range: a caption has no asset, so `src_in` / `src_out` carry
/// its text and its timing is the clip's `at` and length. Both are resolved here
/// so that a plan round-trips through JSON as a statement about frames.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaptionCue {
    pub clip_id: String,
    /// The first timeline frame this caption is on screen.
    pub at: Frame,
    /// How many frames it is on screen.
    pub len: Frame,
    /// The style, resolved to a value. `None` in the IR and an explicit default
    /// are the same look, so they are the same value here — the style table
    /// would otherwise carry two identical rows under two names.
    pub style: CaptionStyle,
    pub text: String,
}

impl CaptionCue {
    /// The first timeline frame after this caption's last.
    pub fn end(&self) -> Frame {
        Frame(self.at.0 + self.len.0)
    }

    /// Is this caption on screen at `frame`?
    ///
    /// `[at, end)`, the same half-open interval every other thing in a plan uses.
    /// A caption that runs from frame 10 to frame 20 is on screen at 10 and 19
    /// and not at 20, which is what makes a back-to-back pair hand over cleanly
    /// instead of overlapping for one frame.
    pub fn alive_at(&self, frame: Frame) -> bool {
        frame.0 >= self.at.0 && frame.0 < self.end().0
    }
}

/// Every cue on a caption track, in placement order.
///
/// A clip that carries no caption body contributes nothing, and a caption whose
/// text is blank is dropped here rather than written as an empty `Dialogue` —
/// an empty line still occupies time in libass and still reserves a line of
/// vertical space, so it is not a no-op.
pub fn cues(track: &film_ir::Track, _fps: Fps) -> Result<Vec<CaptionCue>, ExecError> {
    let mut ordered: Vec<&film_ir::Clip> = track.clips.iter().collect();
    ordered.sort_by_key(|c| c.at.0);
    let mut out = Vec::with_capacity(ordered.len());
    for clip in ordered {
        let Some(body) = caption_body(clip) else {
            continue;
        };
        if body.text.trim().is_empty() {
            continue;
        }
        // A caption has no asset, so there is no rate to convert a source range
        // through: its length is the clip's, in timeline frames. `src_out` is
        // where the text ends and is exclusive, matching every other clip.
        let len = Frame((clip.src_out.0 - clip.src_in.0).max(0));
        if len.0 <= 0 {
            continue;
        }
        out.push(CaptionCue {
            clip_id: clip.id.clone(),
            at: clip.at,
            len,
            style: body.style.clone().unwrap_or_default(),
            text: body.text.clone(),
        });
    }
    Ok(out)
}

fn caption_body(clip: &film_ir::Clip) -> Option<&CaptionBody> {
    clip.caption.as_ref()
}

/// Every distinct style referenced, paired with the name it is filed under,
/// plus the table index each cue resolves to.
///
/// A style used more than once gets one row and one name; a style used by
/// nothing never gets a row. The name and the index come out of the same pass
/// that builds the rows, so a `Dialogue` cannot name a style that has no row,
/// and two distinct styles cannot end up under one name. That pairing is the
/// whole of regression 1.
pub fn style_table(cues: &[CaptionCue]) -> (Vec<(String, CaptionStyle)>, Vec<usize>) {
    let mut out: Vec<(String, CaptionStyle)> = Vec::new();
    let mut named: Vec<usize> = Vec::with_capacity(cues.len());
    for cue in cues {
        let i = match out.iter().position(|(_, e)| *e == cue.style) {
            Some(i) => i,
            None => {
                out.push((style_name(out.len()), cue.style.clone()));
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

/// ASS style name for the `i`th distinct style.
///
/// Names must be **unique**: libass resolves a `Dialogue` style by name, so two
/// styles filed under one name means the later one silently wins and the whole
/// film renders in the last style written. `CaptionStyle` carries no
/// user-supplied name, so an index in first-appearance order cannot collide with
/// anything a film could ask for — and it deliberately never spells `Default`,
/// so a dangling reference falls back to libass's own `Default` instead of
/// quietly inheriting some other caption's look.
pub fn style_name(index: usize) -> String {
    format!("flcap{index}")
}

/// The whole film as one ASS document.
///
/// `width` and `height` are the **playback** resolution, which is not always the
/// canvas: a contact sheet at quarter size still carries the same text, scaled.
/// The document declares `PlayResX` / `PlayResY` and libass scales to the frame
/// it is given, so the same document serves a delivery and a preview.
pub fn document(plan_cues: &[Captions], fps: Fps, width: u32, height: u32) -> String {
    let flat: Vec<&CaptionCue> = plan_cues.iter().flat_map(|t| t.cues.iter()).collect();
    let owned: Vec<CaptionCue> = flat.into_iter().cloned().collect();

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
    let (table, named) = style_table(&owned);
    for (name, style) in &table {
        let _ = writeln!(doc, "{}", style_line(name, style, height));
    }
    let _ = writeln!(doc, "\n[Events]");
    let _ = writeln!(
        doc,
        "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text"
    );

    for (cue, i) in owned.iter().zip(named.iter()) {
        let _ = writeln!(
            doc,
            "Dialogue: 0,{},{},{},{},0,0,0,,{}",
            // Frames first, centisecond conversion second, one rounding.
            ass_time(cue.at, fps),
            ass_time(cue.end(), fps),
            table[*i].0,
            0,
            escape_text(&cue.text)
        );
    }
    doc
}

// ---------------------------------------------------------------- ASS syntax

/// Normalise any accepted spelling to `(r, g, b, a)`, or `None`.
pub fn parse_rgba(hex: &str) -> Option<(u8, u8, u8, u8)> {
    let s = hex.trim().trim_start_matches('#');
    let byte = |i: usize| u8::from_str_radix(s.get(i..i + 2)?, 16).ok();
    match s.len() {
        6 => Some((byte(0)?, byte(2)?, byte(4)?, 255)),
        8 => Some((byte(0)?, byte(2)?, byte(4)?, byte(6)?)),
        _ => None,
    }
}

/// The alpha byte of a `#RRGGBBAA` colour, or 0 when absent or unparseable.
///
/// `AA = 00` is fully transparent, so it is the one value that means "no visible
/// background"; anything else is a background the viewer can see. **This is the
/// single input to the `BorderStyle` decision** — see [`style_line`].
pub fn alpha_of(hex: Option<&str>) -> u8 {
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
///
/// **The one rounding in the whole path.** The caller has already done its frame
/// arithmetic; this converts and stops. See the module docs on why it must not
/// round twice.
pub fn ass_time(f: Frame, fps: Fps) -> String {
    let total_cs = (f.0 as f64 * 100.0 / fps.as_f64()).round().max(0.0) as i64;
    let cs = total_cs % 100;
    let s = total_cs / 100;
    format!("{}:{:02}:{:02}.{:02}", s / 3600, (s / 60) % 60, s % 60, cs)
}

/// Literal braces open ASS override blocks; they have to be escaped or a caption
/// containing `{` silently eats the rest of the line.
pub fn escape_text(t: &str) -> String {
    t.replace('\\', "\\\\")
        .replace('{', "\\{")
        .replace('}', "\\}")
        .replace("\r\n", "\n")
        .replace('\n', "\\N")
}

/// Vertical alignment code: 8 top, 5 middle, 2 bottom.
pub fn alignment(p: CaptionPosition) -> u8 {
    match p {
        CaptionPosition::Top => 8,
        CaptionPosition::Middle => 5,
        CaptionPosition::Bottom => 2,
    }
}

/// The style as one ASS `Style:` line, filed under `name`.
///
/// A caption that is legible at 1080p is unreadable at 720p, so a supplied size
/// is scaled to the film; the safe-area gate is downstream of this.
pub fn style_line(name: &str, style: &CaptionStyle, height: u32) -> String {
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

    // ASS `BorderStyle`: 1 = outline + drop shadow, which never draws
    // `BackColour`; 3 = opaque box, which does. **If and only if the back
    // colour's alpha byte is non-zero** — `AA = 00` is the one value that means
    // "no visible background", and every other value is a background the viewer
    // can see. Under 3 the `Outline` field becomes the box padding, so outline
    // width still reads.
    let border = if alpha_of(style.back_color.as_deref()) > 0 {
        3
    } else {
        1
    };

    let margin_v = (height as f64 * 0.06).round() as u32;
    format!(
        "Style: {name},{font},{size:.0},{primary},{primary},{outline},{back},\
         0,0,0,0,100,100,0,0,{border},{},{},{},{margin_v},{margin_v},{margin_v},1",
        style.outline_width.unwrap_or(3.0),
        style.outline_width.map(|w| w * 0.6).unwrap_or(1.5),
        alignment(style.position)
    )
}

// ------------------------------------------------------------- the pixels

/// Draw one frame's captions, if libass is available.
///
/// **The rasteriser, and why it is not here.** SPEC §1 is one `render()` for
/// every output, so a caption has to be composited into the same `Canvas` the
/// clips are painted into, in the working space, on the frame loop's clock.
/// libass is the rasteriser that already knows how to lay out, wrap, shape and
/// blend CJK text, and its per-frame API (`ass_render_frame`) exists for exactly
/// a frame-stepped compositor — the old path shelled out to the ffmpeg
/// `subtitles` filter instead, which hands a whole timeline to a separate
/// process and is the execution model this rewrite exists to replace.
///
/// Reaching libass needs a **shared** `libass`, loaded at run time. This crate
/// has no binding for one and adding a crate is a dependency decision that is
/// not this module's to make, so the call is declared here and the loader
/// lives in [`rasteriser`]. If libass cannot be found, that is an **error** and
/// not a skip: a film with captions that renders a file with no captions in it
/// is the silent degradation this project has already paid for once, and the
/// project's rule is that unimplemented means error.
pub mod rasteriser {
    use super::CaptionCue;
    use crate::ExecError;

    /// What a rasteriser hands back for one frame: an RGBA overlay, premultiplied.
    #[derive(Debug, Clone, PartialEq)]
    pub struct Overlay {
        pub width: u32,
        pub height: u32,
        /// `width * height * 4` bytes, R, G, B, A.
        pub rgba: Vec<u8>,
    }

    /// Rasterise the cues alive on `frame` into an overlay for the working space.
    ///
    /// Split out as a trait so the *placement* questions — which frames a cue
    /// covers, what happens at a window boundary, what a per-caption style
    /// changes — are testable without a text shaper, and so a libass binding can
    /// be added later without moving a line of this crate's logic.
    pub trait Raster {
        fn raster(
            &mut self,
            cues: &[CaptionCue],
            frame: film_ir::Frame,
            fps: film_ir::Fps,
            width: u32,
            height: u32,
        ) -> Result<Overlay, ExecError>;
    }

    /// libass is not reachable from here.
    ///
    /// Its own error rather than a skipped frame, for the reason the module docs
    /// give: a caption that silently does not appear is indistinguishable from a
    /// caption that was never in the cut, and the one thing worse than a missing
    /// feature is a missing feature that reports success.
    pub fn libass_unavailable(what: &str) -> ExecError {
        ExecError::Unimplemented {
            what: "rasterising captions to pixels",
            phase: "needs a shared libass at run time",
            detail: format!(
                "{what}. film-exec drives libass per frame rather than shelling out to \
                 ffmpeg's `subtitles` filter, so it needs a libass shared library it can \
                 load; the caption document itself is complete and is what `document()` returns"
            ),
        }
    }
}
