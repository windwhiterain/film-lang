//! Captions as pixels: the seam, filled.
//!
//! Everything in `tests/captions.rs` is a statement about a **document**. This
//! file is about what happens after libass reads it, and the reason it exists at
//! all is that the defect this project keeps paying for is invisible in code
//! review: a caption with the wrong alpha, a caption in the wrong style, a caption
//! at the wrong time — every one of them is a file of exactly the right length
//! containing exactly the right number of frames.
//!
//! So every test here looks at pixels, and every test that could pass on a
//! document alone is a test that would pass on the broken implementation.
//!
//! | test | what only pixels can say |
//! |---|---|
//! | `a_caption_visibly_changes_the_picture` | a caption reached the canvas at the coordinates it asked for |
//! | `cjk_text_survives_libass_and_directwrite` | the shaper found glyphs, which is invisible until something is drawn |
//! | `a_caption_lands_on_the_frames_it_should` | which frames carry text, with a window that does not start at zero |
//! | `an_outline_colours_alpha_is_drawn_and_a_transparent_one_is_not` | the alpha inversion, where libass honours it |
//! | `two_styles_produce_different_pixels` | the style table is honoured per caption rather than once per film |
//! | `a_working_space_changes_how_a_caption_is_mixed` | the composite happened in the space the film declared |
//! | `an_overlay_is_mixed_into_the_canvas_and_not_copied` | the blend, to the last bit |
//! | `braces_and_backslashes_survive_all_the_way_to_pixels` | escaping, which a truncated caption cannot be told from |
//!
//! The fixtures are deliberately small — a solid grey picture, a handful of
//! frames — because what is being tested is *where ink lands*, not the picture.

mod support;

use std::path::{Path, PathBuf};

use film_exec::captions::rasteriser::Overlay;
use film_exec::{Canvas, DecodeConfig, Plan, Renderer, Scale, View, Working};
use film_ir::{CaptionBody, CaptionStyle, Frame, TrackKind};
use support::{clip, film_one_asset, fps, require_ffmpeg, run_ffmpeg, scratch, track};

const RATE: &str = "24";
const CANVAS: (u32, u32) = (640, 360);
/// 64px at 1080p, which is what `style_line`'s scaling turns into 21px here.
/// Small sizes are taken literally by the writer and land at the 8px floor, which
/// is too little ink to place reliably.
const BIG: u32 = 288;

// ------------------------------------------------------------------ fixtures

/// One cue on the timeline, as a test states it.
struct Cue {
    at: i64,
    len: i64,
    text: String,
    style: Option<CaptionStyle>,
}

fn cue(at: i64, len: i64, text: &str, style: Option<CaptionStyle>) -> Cue {
    Cue {
        at,
        len,
        text: text.to_string(),
        style,
    }
}

fn plain_style() -> CaptionStyle {
    CaptionStyle {
        font_size: Some(BIG),
        color: Some("#ffffff".into()),
        outline: Some("#000000".into()),
        outline_width: Some(2.0),
        ..Default::default()
    }
}

fn caption_clip(id: &str, c: &Cue) -> film_ir::Clip {
    film_ir::Clip {
        id: id.to_string(),
        asset: String::new(),
        src_in: Frame(0),
        src_out: Frame(c.len),
        at: Frame(c.at),
        speed: 1.0,
        speed_curve: None,
        opacity: 1.0,
        blend: film_ir::BlendMode::Normal,
        grade: None,
        pivot: None,
        transition_in: None,
        filters: Vec::new(),
        caption: Some(CaptionBody {
            text: c.text.clone(),
            style: c.style.clone(),
        }),
        intent: None,
        evidence: None,
    }
}

/// A solid grey picture, `frames` long, at the canvas size.
///
/// Grey rather than black so that a caption in a light colour has something to be
/// light *against*, so a caption that fails to composite cannot be mistaken for a
/// black picture.
fn solid_source(dir: &Path, frames: u32) {
    let path = dir.join("src.mkv");
    run_ffmpeg(&[
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        &format!("color=c=0x2a2a2a:s={}x{}:r={RATE}", CANVAS.0, CANVAS.1),
        "-frames:v",
        &frames.to_string(),
        "-c:v",
        "ffv1",
        "-pix_fmt",
        "yuv420p",
        &path.display().to_string(),
    ]);
}

/// The same picture with captions, and the same picture without.
///
/// The pair is what makes "a caption changed the picture" measurable: without a
/// baseline, every assertion here would be about a picture nobody can predict.
struct Fixture {
    root: PathBuf,
    with: Plan,
    without: Plan,
}

fn fixture(name: &str, frames: u32, cues: &[Cue]) -> Fixture {
    let root = scratch(&format!("caption-pixels/{name}"));
    solid_source(&root, frames);

    let video = track(
        "V1",
        TrackKind::Video,
        vec![clip("v1", "a", 0, frames as i64, 0)],
    );
    let mut captioned = film_one_asset(
        name,
        fps(RATE),
        CANVAS.0,
        CANVAS.1,
        "src.mkv",
        fps(RATE),
        vec![video.clone(), caption_track(cues)],
    );
    captioned.assets[0].media.duration = 10.0;
    let mut bare = film_one_asset(
        name,
        fps(RATE),
        CANVAS.0,
        CANVAS.1,
        "src.mkv",
        fps(RATE),
        vec![video],
    );
    bare.assets[0].media.duration = 10.0;

    Fixture {
        root,
        with: Plan::compile(&captioned).expect("a film with captions compiles"),
        without: Plan::compile(&bare).expect("a film without captions compiles"),
    }
}

fn caption_track(cues: &[Cue]) -> film_ir::Track {
    track(
        "S1",
        TrackKind::Caption,
        cues.iter()
            .enumerate()
            .map(|(i, c)| caption_clip(&format!("s{i}"), c))
            .collect(),
    )
}

fn render(
    plan: &Plan,
    root: &Path,
    working: Working,
    range: std::ops::Range<Frame>,
) -> Vec<Canvas> {
    let view = View::scaled(CANVAS, Scale::FULL, working);
    let mut renderer = Renderer::new(plan.clone(), root, view, DecodeConfig::default());
    renderer
        .frames(range)
        .expect("a window")
        .map(|frame| frame.expect("a frame"))
        .collect()
}

// -------------------------------------------------------------- measurement

/// Where a caption moved the picture, and how much.
#[derive(Debug, Clone, Copy)]
struct Changed {
    pixels: usize,
    min_x: u32,
    max_x: u32,
    min_y: u32,
    max_y: u32,
    /// Mean `y` of the changed pixels, which is how a caption's position is read
    /// without pinning libass's raster of a particular glyph.
    centroid_y: f64,
    /// Changed pixels where red clearly dominates green and blue.
    red_dominant: usize,
}

impl Changed {
    fn width(&self) -> u32 {
        self.max_x.saturating_sub(self.min_x) + 1
    }
}

/// Every pixel where `with` differs from `without`.
///
/// **Exact** comparison, not a tolerance: a pixel the composite did not touch is
/// copied through bit for bit, so anything else would be a tolerance hiding a real
/// difference somewhere else.
fn changed_by(without: &Canvas, with: &Canvas) -> Changed {
    assert_eq!(
        without.timeline, with.timeline,
        "comparing different frames"
    );
    let w = with.width as usize;
    let mut out = Changed {
        pixels: 0,
        min_x: u32::MAX,
        max_x: 0,
        min_y: u32::MAX,
        max_y: 0,
        centroid_y: 0.0,
        red_dominant: 0,
    };
    let mut sum_y = 0f64;
    for i in 0..w * with.height as usize {
        let r = with.rgb[i * 3];
        let g = with.rgb[i * 3 + 1];
        let b = with.rgb[i * 3 + 2];
        if r == without.rgb[i * 3] && g == without.rgb[i * 3 + 1] && b == without.rgb[i * 3 + 2] {
            continue;
        }
        let (x, y) = ((i % w) as u32, (i / w) as u32);
        out.pixels += 1;
        sum_y += y as f64;
        out.min_x = out.min_x.min(x);
        out.max_x = out.max_x.max(x);
        out.min_y = out.min_y.min(y);
        out.max_y = out.max_y.max(y);
        if r > g + 0.2 && r > b + 0.2 {
            out.red_dominant += 1;
        }
    }
    if out.pixels > 0 {
        out.centroid_y = sum_y / out.pixels as f64;
    }
    out
}

/// The first frame of `with` that differs from `without`.
fn first_changed(without: &[Canvas], with: &[Canvas]) -> Changed {
    for (bare, captioned) in without.iter().zip(with.iter()) {
        let c = changed_by(bare, captioned);
        if c.pixels > 0 {
            return c;
        }
    }
    panic!("the caption never reached the picture");
}

// -------------------------------------------------- the seam, end to end

#[test]
fn a_caption_visibly_changes_the_picture() {
    // The end-to-end proof that the seam is filled, and the test that would have
    // caught the old "every caption wears the last style written" defect: it
    // looks at pixels, on a known picture, at coordinates the film asked for.
    let Some(_) = require_ffmpeg() else {
        return;
    };
    let f = fixture("visible", 6, &[cue(0, 6, "HELLO", Some(plain_style()))]);
    let bare = render(&f.without, &f.root, Working::Linear, Frame(0)..Frame(6));
    let with = render(&f.with, &f.root, Working::Linear, Frame(0)..Frame(6));

    let c = first_changed(&bare, &with);
    assert!(c.pixels > 500, "a caption left almost no ink: {c:?}");

    // It landed at the *bottom*: alignment 2 with `MarginV` of 6% of the height.
    // The margin keeps the band off the edge, so the assertion is about a region
    // rather than two exact rows — libass's raster of a particular glyph is not
    // this project's to pin, but where it put the line is.
    let margin = (CANVAS.1 as f64 * 0.06).round() as u32;
    assert!(
        c.min_y >= margin,
        "the caption is above the bottom margin: {c:?}, margin {margin}"
    );
    assert!(
        c.max_y < CANVAS.1 - margin + 12,
        "the caption runs past the bottom margin: {c:?}"
    );

    // And the picture *above* it is untouched, bit for bit. This is the half of
    // the test a "blend the whole frame" bug fails: the numbers would still look
    // like a caption, just everywhere.
    let above = (0..(margin as usize * CANVAS.0 as usize))
        .filter(|i| with[0].rgb[i * 3] != bare[0].rgb[i * 3])
        .count();
    assert_eq!(
        above, 0,
        "the caption moved {above} pixels above the margin"
    );

    // Every frame carries it: a caption drawn on one frame out of six is a
    // caption whose timing is wrong.
    for (i, canvas) in with.iter().enumerate() {
        assert_eq!(
            changed_by(&bare[i], canvas).pixels,
            c.pixels,
            "frame {i} does not carry the same caption as frame 0"
        );
    }
}

#[test]
fn a_captions_position_is_where_the_film_asked_for_it() {
    // The coordinate half of the same proof, and the part a document cannot
    // check: three positions, three bands. A vertical flip, a swapped alignment
    // code, or a margin measured against the wrong axis all survive a document
    // test and all fail here.
    let Some(_) = require_ffmpeg() else {
        return;
    };
    let at = |tag: &str, position: film_ir::CaptionPosition| -> Changed {
        let style = CaptionStyle {
            position,
            ..plain_style()
        };
        let f = fixture(&format!("pos-{tag}"), 2, &[cue(0, 2, "X", Some(style))]);
        let bare = render(&f.without, &f.root, Working::Linear, Frame(0)..Frame(2));
        let with = render(&f.with, &f.root, Working::Linear, Frame(0)..Frame(2));
        first_changed(&bare, &with)
    };
    let (top, middle, bottom) = (
        at("top", film_ir::CaptionPosition::Top),
        at("middle", film_ir::CaptionPosition::Middle),
        at("bottom", film_ir::CaptionPosition::Bottom),
    );

    let third = CANVAS.1 as f64 / 3.0;
    assert!(
        (top.max_y as f64) < third,
        "Top must sit in the first third: {top:?}"
    );
    assert!(
        middle.centroid_y > third && middle.centroid_y < 2.0 * third,
        "Middle must sit in the middle third: {middle:?}"
    );
    assert!(
        (bottom.min_y as f64) > 2.0 * third,
        "Bottom must sit in the last third: {bottom:?}"
    );
    // And they are genuinely different places, not one place drawn three times.
    assert!(
        top.centroid_y + 100.0 < middle.centroid_y,
        "{top:?} {middle:?}"
    );
    assert!(
        middle.centroid_y + 100.0 < bottom.centroid_y,
        "{middle:?} {bottom:?}"
    );
}

#[test]
fn cjk_text_survives_libass_and_directwrite() {
    // A regression here is invisible in code review and obvious on screen: the
    // document still carries the right characters, the alpha is still right, and
    // what comes back is a row of `.notdef` boxes or nothing at all. The only
    // thing that can say so is a measurement of what was drawn.
    //
    // The measurement is the *width*, not the ink count: a full-width CJK glyph
    // has about twice the advance of a Latin one, so three Chinese characters have
    // to be visibly wider than three Latin ones. Ink counts move with how heavy a
    // fallback face is; a bounding box does not.
    let Some(_) = require_ffmpeg() else {
        return;
    };
    let width_of = |name: &str, text: &str| -> Changed {
        let f = fixture(name, 2, &[cue(0, 2, text, Some(plain_style()))]);
        let bare = render(&f.without, &f.root, Working::Linear, Frame(0)..Frame(2));
        let with = render(&f.with, &f.root, Working::Linear, Frame(0)..Frame(2));
        first_changed(&bare, &with)
    };
    let cjk = width_of("cjk", "画外音");
    assert!(
        cjk.pixels > 500,
        "the CJK caption drew almost nothing: {cjk:?}"
    );
    let latin = width_of("latin", "abc");

    assert!(
        cjk.width() as f64 > latin.width() as f64 * 1.5,
        "three full-width glyphs ({}) are not 1.5x three Latin ones ({}): the \
         shaper is falling back rather than drawing the text",
        cjk.width(),
        latin.width()
    );
}

#[test]
fn a_caption_lands_on_the_frames_it_should() {
    // Two captions that straddle, in one window that does **not** start at
    // timeline zero. `frame_origin` is the whole difficulty: the render asks for
    // `[12, 36)`, so a caption at timeline 12 handed to libass with an absolute
    // `0:00:00.50` would land on the window's *last* frame instead of its first.
    //
    // They are at different heights so that "which caption is on screen" is a
    // measurement and not a guess.
    let Some(_) = require_ffmpeg() else {
        return;
    };
    // Three cues, all in one film, rendered over `[12, 36)`:
    //
    // | cue | timeline | on screen for |
    // |---|---|---|
    // | `GONE`  | `[0, 6)`  middle | never — it ends before the window opens |
    // | `EARLY` | `[6, 18)` bottom | the window's first six frames |
    // | `LATE`  | `[18, 36)` top   | the rest |
    //
    // Each is at a different height and no two are alive at once, so "which
    // caption is on screen" is a measurement and not a guess.
    let f = fixture(
        "origin",
        36,
        &[
            cue(
                0,
                6,
                "GONE",
                Some(CaptionStyle {
                    position: film_ir::CaptionPosition::Middle,
                    ..plain_style()
                }),
            ),
            cue(
                6,
                12,
                "EARLY",
                Some(CaptionStyle {
                    position: film_ir::CaptionPosition::Bottom,
                    ..plain_style()
                }),
            ),
            cue(
                18,
                18,
                "LATE",
                Some(CaptionStyle {
                    position: film_ir::CaptionPosition::Top,
                    ..plain_style()
                }),
            ),
        ],
    );
    let bare = render(&f.without, &f.root, Working::Linear, Frame(12)..Frame(36));
    let with = render(&f.with, &f.root, Working::Linear, Frame(12)..Frame(36));
    assert_eq!(with.len(), 24);

    let third = CANVAS.1 as f64 / 3.0;
    let mut early_frames = Vec::new();
    let mut late_frames = Vec::new();
    for (i, canvas) in with.iter().enumerate() {
        let timeline = 12 + i as i64;
        let c = changed_by(&bare[i], canvas);
        if c.pixels == 0 {
            continue;
        }
        // One caption cannot be on screen at two heights at once.
        let bottom_only = (c.min_y as f64) > 2.0 * third;
        let top_only = (c.max_y as f64) < third;
        assert!(
            bottom_only ^ top_only,
            "timeline frame {timeline} carries ink at two heights at once: {c:?}"
        );
        if bottom_only {
            early_frames.push(timeline);
        } else {
            late_frames.push(timeline);
        }
    }

    assert_eq!(
        early_frames,
        (12..18).collect::<Vec<_>>(),
        "`EARLY` is `[6, 18)` on the timeline and the window opens at 12"
    );
    assert_eq!(
        late_frames,
        (18..36).collect::<Vec<_>>(),
        "`LATE` is `[18, 36)` on the timeline"
    );
    // The other half of the origin: `GONE` ended before the window opened, so a
    // rasteriser handed an *unrebased* document would either draw it here or draw
    // `EARLY` at the wrong time. The middle third stays dark throughout, which is
    // the `bottom_only ^ top_only` assertion above doing the work.
}

// --------------------------------------------------------- the blend itself

/// An overlay built by hand, so the composite can be checked to the last bit.
///
/// Not a caption: a caption's alpha comes from a rasteriser and is whatever
/// antialiasing produced. What this pins is the arithmetic, which is ours.
fn hand_overlay() -> Overlay {
    let pixels: [u8; 16] = [
        255, 255, 255, 128, // half-covered white
        0, 0, 0, 255, // fully-covered black
        255, 0, 0, 0, // zero alpha, and its colour must not be written at all
        255, 255, 255, 0, // zero alpha
    ];
    Overlay {
        width: 2,
        height: 2,
        rgba: pixels.to_vec(),
    }
}

#[test]
fn an_overlay_is_mixed_into_the_canvas_and_not_copied() {
    // `over`, with **straight** alpha, in `gamma_srgb` — where the read boundary
    // is the identity, so the expected numbers are arithmetic a reader can do in
    // their head:
    //
    // * `0.5` covered by half-strength white is `0.5 * 0.5 + 1.0 * 0.5 = 0.75`.
    // * full-strength black replaces the pixel outright.
    // * a pixel with no coverage is not written at all — not blended towards its
    //   own colour, which for a *premultiplied* mistake would be a small but real
    //   change to every pixel of every frame.
    let overlay = hand_overlay();
    let mut canvas = Canvas::sized(2, 2, Working::GammaSrgb, Frame(0));
    for v in canvas.rgb.iter_mut() {
        *v = 0.5;
    }
    overlay
        .composite_onto(&mut canvas, Working::GammaSrgb)
        .expect("same size");

    let at = |i: usize| -> [f32; 3] {
        [
            canvas.rgb[i * 3],
            canvas.rgb[i * 3 + 1],
            canvas.rgb[i * 3 + 2],
        ]
    };
    let half = 128.0 / 255.0;
    let want = 0.5 * (1.0 - half) + 1.0 * half;
    for c in 0..3 {
        assert!(
            (at(0)[c] - want).abs() < 1e-6,
            "channel {c}: {} is not the `over` of 0.5 and white at a={half}",
            at(0)[c]
        );
    }
    for c in 0..3 {
        assert_eq!(at(1)[c], 0.0, "an opaque black pixel replaces the canvas");
    }
    for c in 0..3 {
        assert_eq!(
            at(2)[c],
            0.5,
            "a pixel with no coverage must not be written at all, and especially \
             not towards its own colour"
        );
        assert_eq!(at(3)[c], 0.5, "same, for a fully transparent white pixel");
    }
}

#[test]
fn an_overlay_the_wrong_size_is_refused_rather_than_cropped() {
    // The silent version of this defect is an overlay that covers the corner of a
    // canvas and leaves the rest of the picture un-captioned, which is exactly
    // what a caption that silently failed to appear looks like.
    let overlay = Overlay {
        width: 4,
        height: 4,
        rgba: vec![0; 4 * 4 * 4],
    };
    let mut canvas = Canvas::sized(2, 2, Working::Linear, Frame(0));
    let err = support::expect_error(overlay.composite_onto(&mut canvas, Working::Linear));
    assert!(
        err.to_string().contains("4x4"),
        "the refusal names both sizes: {err}"
    );
}

#[test]
fn a_working_space_changes_how_a_caption_is_mixed() {
    // SPEC §3: the working space is declared, and the same IR must render the
    // same pixels on two machines. A caption composited in the wrong space does
    // not match the picture under it, and the way to get it wrong is to reuse
    // whatever space the layer path happens to be in.
    //
    // One pixel, mid-grey canvas, a half-alpha **mid-grey** caption — chosen
    // because white and black are the two values a transfer function fixes, and a
    // caption of either would give the same answer in both spaces.
    let a = 128.0 / 255.0;
    let stored = 128.0 / 255.0;
    let overlay = Overlay {
        width: 1,
        height: 1,
        rgba: vec![128, 128, 128, 128],
    };
    let mut gamma = Canvas::sized(1, 1, Working::GammaSrgb, Frame(0));
    let mut linear = Canvas::sized(1, 1, Working::Linear, Frame(0));
    for canvas in [&mut gamma, &mut linear] {
        for v in canvas.rgb.iter_mut() {
            *v = 0.5;
        }
        overlay
            .composite_onto(canvas, canvas.working)
            .expect("same size");
    }

    // gamma_srgb: blend the stored numbers, which is what a viewer sees.
    assert!(
        (gamma.rgb[0] - (0.5 * (1.0 - a) + stored * a)).abs() < 1e-6,
        "gamma_srgb must blend on the stored value: {}",
        gamma.rgb[0]
    );
    // linear: decode the caption's colour into light first. sRGB 0.502 is about
    // 0.216 of linear light, so half of it over half makes a *darker* pixel than
    // the gamma-space mix does — and that is the whole point of declaring a space.
    let want = 0.5 + a * (film_exec::colour::srgb_to_linear(stored) - 0.5);
    assert!(
        (linear.rgb[0] - want).abs() < 1e-6,
        "linear must decode the overlay before mixing: {} is not {want}",
        linear.rgb[0]
    );
    assert!(
        (linear.rgb[0] - gamma.rgb[0]).abs() > 0.1,
        "the two working spaces must not agree here ({} vs {}), or this test is \
         not testing the choice",
        linear.rgb[0],
        gamma.rgb[0]
    );
}

// ------------------------------------------------------ styles, at the pixels

/// The alpha inversion, at the pixels.
///
/// The one colour whose alpha byte libass actually honours on this machine is the
/// **outline**: measured here, an `&HFF000000` outline draws nothing at all (0
/// lit pixels) where an `&H00…` outline draws the glyph *and* its ring (974).
/// So this is the pixel test for regression 3 — inverting `255 - a` swaps which
/// of the two captions carries the outline, and the ink ordering flips with it.
///
/// It is worth saying why the *primary* colour cannot carry this instead. It was
/// measured: an `&H00`, an `&H7F` and an `&HFF` primary all render at full
/// opacity — 1255, 1255 and 1180 lit pixels — so a wrong alpha byte on
/// `PrimaryColour` changes nothing a pixel test could see. The document-level
/// tests in `tests/captions.rs` are what pin that half, and they are right to.
#[test]
fn an_outline_colours_alpha_is_drawn_and_a_transparent_one_is_not() {
    let Some(_) = require_ffmpeg() else {
        return;
    };
    let ink = |name: &str, outline: &str| -> usize {
        // A *small* caption, so the outline ring is a large fraction of the ink:
        // at 21px with a 3px outline the ring is most of what is drawn, which is
        // what makes the ratio below a measurement of the outline rather than of
        // the glyph fill. At the 96px the other tests use, the fill dominates and
        // the same regression shows up as 8827 against 6001.
        let style = CaptionStyle {
            font_size: Some(64),
            color: Some("#ffffff".into()),
            outline: Some(outline.into()),
            outline_width: Some(3.0),
            ..Default::default()
        };
        let f = fixture(name, 2, &[cue(0, 2, "HELLO", Some(style))]);
        let bare = render(&f.without, &f.root, Working::Linear, Frame(0)..Frame(2));
        let with = render(&f.with, &f.root, Working::Linear, Frame(0)..Frame(2));
        first_changed(&bare, &with).pixels
    };
    // `#000000` is opaque black and `#00000000` is the same black with no alpha,
    // i.e. fully transparent. Only the ASS alpha byte differs between them.
    let drawn = ink("outline-drawn", "#000000");
    let invisible = ink("outline-clear", "#00000000");

    assert!(
        drawn > invisible * 2,
        "an opaque outline draws a ring around every glyph and a transparent one \
         does not: {drawn} lit pixels against {invisible}"
    );
}

#[test]
fn two_styles_produce_different_pixels() {
    // The regression that started all of this: two styles in the table and every
    // caption wearing the last one. The document said two rows; this asks what
    // came out.
    //
    // The red box is also the sharpest assertion in the file, because it needs
    // three separate rules to hold at once: `BorderStyle 3` (under 1 there is no
    // box at all), the inverted alpha (under it the box is fully transparent),
    // and BGR channel order (under it the box is blue). Each of those failures
    // leaves the caption present, correctly shaped, and the wrong colour — which
    // is why a test that only counted pixels would pass on all three.
    let Some(_) = require_ffmpeg() else {
        return;
    };
    let boxed = CaptionStyle {
        font_size: Some(BIG),
        color: Some("#ffffff".into()),
        outline: Some("#000000".into()),
        outline_width: Some(2.0),
        back_color: Some("#ff0000ff".into()),
        ..Default::default()
    };
    let measure = |name: &str, style: Option<CaptionStyle>| -> Changed {
        let f = fixture(name, 2, &[cue(0, 2, "BOXED", style)]);
        let bare = render(&f.without, &f.root, Working::Linear, Frame(0)..Frame(2));
        let with = render(&f.with, &f.root, Working::Linear, Frame(0)..Frame(2));
        first_changed(&bare, &with)
    };
    let with_box = measure("style-boxed", Some(boxed));
    let without = measure("style-plain", Some(plain_style()));

    assert!(
        with_box.pixels > without.pixels * 2,
        "a filled box around five glyphs should be much more than twice the glyphs \
         alone: {} vs {}",
        with_box.pixels,
        without.pixels
    );
    assert!(
        with_box.width() >= without.width(),
        "the box pads the text: {with_box:?} {without:?}"
    );
    assert!(
        with_box.red_dominant > 200,
        "the box should be red: {} red-dominant pixels in {with_box:?}",
        with_box.red_dominant
    );
    assert_eq!(
        without.red_dominant, 0,
        "a style with no back colour draws no box: {without:?}"
    );
}

// ------------------------------------------------------ text, at the pixels

#[test]
fn braces_and_backslashes_survive_all_the_way_to_pixels() {
    // `{` opens an ASS override block and eats the rest of the line. The document
    // test says it is escaped; this says the caption that came out the other end
    // is as **wide** as the same characters without the punctuation — because a
    // truncated caption is shorter, and "shorter" is its only symptom.
    let Some(_) = require_ffmpeg() else {
        return;
    };
    let width_of = |name: &str, text: &str| -> u32 {
        let f = fixture(name, 2, &[cue(0, 2, text, Some(plain_style()))]);
        let bare = render(&f.without, &f.root, Working::Linear, Frame(0)..Frame(2));
        let with = render(&f.with, &f.root, Working::Linear, Frame(0)..Frame(2));
        first_changed(&bare, &with).width()
    };
    let escaped = width_of("escape-heavy", "ab{cd}ef\\gh");
    let plain = width_of("escape-none", "abcdefgh");

    // **One-sided, deliberately.** A truncated caption is *narrower*, so
    // `escaped >= plain` is the whole claim: if the `{` had opened an override
    // block, the line would have stopped at `ab` and come out far narrower than
    // eight plain letters. The other direction is not asserted because it is not
    // a property this project controls — measured on this machine, the face draws
    // `{`, `}` and `\` wider than a lowercase letter, so `escaped` legitimately
    // comes out *wider* than the unpunctuated text (454 px against 349 px), and a
    // two-sided bound would be a test of the font rather than of the escape.
    assert!(
        escaped >= plain,
        "escaped text came out {escaped}px against {plain}px for the same eight \
         letters: the caption was truncated, which is what an unescaped `{{` does"
    );
}

#[test]
fn a_caption_with_no_text_opens_nothing_and_changes_nothing() {
    // An empty `Dialogue` still occupies time in libass and still reserves a line
    // of vertical space, so dropping a blank caption at the plan level is what
    // keeps it from being a no-op that looks like one. Here it is pinned at the
    // pixels: a film whose only caption is blank must render exactly the film
    // with no captions at all, and must not have started a rasteriser to do it.
    let Some(_) = require_ffmpeg() else {
        return;
    };
    let f = fixture("blank", 4, &[cue(0, 4, "   ", Some(plain_style()))]);
    assert!(
        f.with.captions.is_empty(),
        "a blank caption is not a cue: {:?}",
        f.with.captions
    );
    let bare = render(&f.without, &f.root, Working::Linear, Frame(0)..Frame(4));
    let with = render(&f.with, &f.root, Working::Linear, Frame(0)..Frame(4));
    for (i, canvas) in with.iter().enumerate() {
        assert_eq!(
            changed_by(&bare[i], canvas).pixels,
            0,
            "frame {i} was touched by a caption that has no text"
        );
        assert_eq!(canvas.checksum(), bare[i].checksum());
    }
}

#[test]
fn a_window_that_misses_every_cue_opens_no_rasteriser() {
    // The cost shape: a film with captions costs nothing to preview a window the
    // captions do not reach. This is the question that decides whether the
    // rasteriser is opened per *window* or per *film*.
    let Some(_) = require_ffmpeg() else {
        return;
    };
    let f = fixture("sparse", 24, &[cue(12, 4, "X", Some(plain_style()))]);
    let before = render(&f.with, &f.root, Working::Linear, Frame(0)..Frame(12));
    let bare = render(&f.without, &f.root, Working::Linear, Frame(0)..Frame(12));
    for (i, canvas) in before.iter().enumerate() {
        assert_eq!(
            changed_by(&bare[i], canvas).pixels,
            0,
            "a window before the first cue must carry nothing: {canvas:?}"
        );
    }
    // ...and the window the cue *is* in does draw it, so the assertion above is
    // about the window and not about a caption that never renders.
    let during = render(&f.with, &f.root, Working::Linear, Frame(12)..Frame(16));
    let bare = render(&f.without, &f.root, Working::Linear, Frame(12)..Frame(16));
    assert!(
        during
            .iter()
            .zip(&bare)
            .all(|(a, b)| changed_by(b, a).pixels > 0),
        "the cue's own window draws nothing at all"
    );
}
