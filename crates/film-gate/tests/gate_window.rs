//! A windowed render must be gated in programme time.
//!
//! # The defect this file exists for
//!
//! `film-lang gate --output <file>` takes **any** file, and the most likely one
//! to hand it is a range somebody just rendered — `film-lang look draft`
//! renders `plan.range`, and `film_exec::render_to_file` takes an arbitrary
//! `Range<Frame>`. Before `GateOptions::frame_origin` existed, every gate
//! assumed the file started at timeline frame 0, so every frame it reported was
//! shifted by the window's start: legal-looking, correctly formatted, exit
//! code 0. Nothing in that report is distinguishishable from a correct one.
//!
//! # What is pinned
//!
//! | # | claim |
//! |---|---|
//! | 1 | a range render gated with its true origin names the same timeline frame a full render of the same region does |
//! | 2 | the same window gated with `Frame(0)` names a **different** frame, and the difference is exactly the origin |
//! | 3 | a cut one frame before the window is not examined; a cut on the window's first frame is |
//! | 4 | a caption the window never rendered is not reported |
//! | 5 | a whole-film render with the default options reports what it reported before the origin existed |

mod support;

use film_gate::GateOptions;
use film_gate::gates::{black_gate, caption_gate, cut_pop_gate};
use film_ir::{CaptionBody, CaptionStyle, Film, Frame, Severity, TrackKind};
use support::{
    asset, clip, fps24, frames_of, make_solid, opts, render_window, require_ffmpeg, scratch, track,
};

/// The severity as the JSON payload spells it, so the pinned list is the one an
/// agent reads rather than a Rust variant name.
fn severity_name(s: Severity) -> &'static str {
    match s {
        Severity::Error => "error",
        Severity::Warning => "warning",
    }
}

/// White / black / white, 24 frames each, at timeline frames 0, 24 and 48.
///
/// The black run sits at frames 24..48 and lies **entirely inside** the window
/// these tests render, which is what makes claim 1 a comparison rather than a
/// coincidence: a fault that the window's edges clip would have no single
/// "correct" frame to compare against.
fn window_film(dir: &std::path::Path) -> Film {
    make_solid(dir, "white.mkv", 24, "white");
    make_solid(dir, "black.mkv", 24, "black");
    let mut film = Film::new("window", fps24(), 64, 64);
    film.assets.push(asset("w", "white.mkv", 64, 64));
    film.assets.push(asset("b", "black.mkv", 64, 64));
    film.tracks = vec![track(
        "V1",
        TrackKind::Video,
        vec![
            clip("c1", "w", 0, 24, 0),
            clip("c2", "b", 0, 24, 24),
            clip("c3", "w", 0, 24, 48),
        ],
    )];
    film
}

/// The same picture, with cuts on both sides of a window boundary.
///
/// Cut positions come from `film_media::cut_points`, which reports where a clip
/// **starts** relative to the one before it. Clips at 0, 35, 36 and 48 therefore
/// put cuts at 35, 36 and 48 — 35 is exactly one frame before a window that
/// starts at 36, and 36 is exactly on it. Adjacent cuts need a one-frame clip;
/// that is the only way to put two cuts on neighbouring frames.
fn cut_film(dir: &std::path::Path) -> Film {
    make_solid(dir, "white.mkv", 60, "white");
    let mut film = Film::new("cuts", fps24(), 64, 64);
    film.assets.push(asset("w", "white.mkv", 64, 64));
    film.tracks = vec![track(
        "V1",
        TrackKind::Video,
        vec![
            clip("c1", "w", 0, 24, 0),
            clip("c2", "w", 24, 25, 35),
            clip("c3", "w", 25, 36, 36),
            clip("c4", "w", 36, 48, 48),
        ],
    )];
    film
}

// ---------------------------------------------------------------------------
// 1 + 2. The black span, at the true origin and at frame 0
// ---------------------------------------------------------------------------

#[test]
fn a_windowed_black_span_is_reported_at_the_timeline_frame_a_full_render_names() {
    let Some(_ffmpeg) = require_ffmpeg() else {
        return;
    };
    let dir = scratch("gate_window_black");
    let film = window_film(&dir);

    let full = render_window(&film, &dir, "full.mkv", Frame(0)..Frame(72));
    let window = render_window(&film, &dir, "window.mkv", Frame(12)..Frame(60));

    // The full render holds 72 frames and the window holds 48, so the two files
    // are genuinely different files and one cannot be standing in for the other.
    let whole = black_gate(&film, &full, &opts(Frame(0))).expect("blackdetect runs");
    assert_eq!(
        frames_of(&whole),
        vec![24],
        "the black run starts at timeline frame 24 (1.0s into a 24fps programme)"
    );

    // The window starts at frame 12, so the same run appears 12 frames into the
    // file. Read as a timeline frame without the origin, that is frame 12 —
    // the wrong shot, reported confidently.
    let windowed = black_gate(&film, &window, &opts(Frame(12))).expect("blackdetect runs");
    assert_eq!(
        frames_of(&windowed),
        vec![24],
        "a window gated with its true origin agrees with the full render"
    );

    let wrong = black_gate(&film, &window, &opts(Frame(0))).expect("blackdetect runs");
    assert_eq!(
        frames_of(&wrong),
        vec![12],
        "with Frame(0) the same fault is reported 12 frames early — the origin, \
         and nothing else"
    );
    assert_ne!(
        wrong[0].at, windowed[0].at,
        "the two must actually differ, or this test is not testing anything"
    );
}

#[test]
fn the_black_message_reads_as_a_programme_time_not_a_file_time() {
    let Some(_ffmpeg) = require_ffmpeg() else {
        return;
    };
    let dir = scratch("gate_window_black_message");
    let film = window_film(&dir);
    let window = render_window(&film, &dir, "window.mkv", Frame(12)..Frame(60));

    let at_origin = black_gate(&film, &window, &opts(Frame(12))).expect("blackdetect runs");
    let message = &at_origin[0].message;
    assert!(
        message.contains("1.00s into the programme"),
        "the span is 1.0s long wherever it is read from, and its start must be \
         the programme's: {message}"
    );

    // The file says the run starts at 0.5s. Reported without the origin the
    // message would say 0.50s — a number that is true of the file and false of
    // the programme.
    let at_zero = black_gate(&film, &window, &opts(Frame(0))).expect("blackdetect runs");
    assert!(
        at_zero[0].message.contains("0.50s into the programme"),
        "the un-rebased form, pinned so the two cannot be confused: {}",
        at_zero[0].message
    );
}

// ---------------------------------------------------------------------------
// 3. Cuts at the window's edge
// ---------------------------------------------------------------------------

#[test]
fn a_cut_one_frame_before_the_window_is_not_examined_and_one_on_it_is() {
    let Some(_ffmpeg) = require_ffmpeg() else {
        return;
    };
    let dir = scratch("gate_window_cuts");
    let film = cut_film(&dir);
    let window = render_window(&film, &dir, "window.mkv", Frame(36)..Frame(60));

    // The fixture has no audio, so every examined cut reports "could not read
    // audio" — which is the useful shape here: one finding per cut the gate
    // actually looked at, named with that cut's frame. It is not a pop
    // measurement, and this test is about which cuts were examined.
    let inside = cut_pop_gate(&film, &window, &opts(Frame(36)));
    assert_eq!(
        frames_of(&inside),
        vec![36, 48],
        "a cut on the window's first frame is inside; the one frame before is not"
    );

    let from_zero = cut_pop_gate(&film, &window, &opts(Frame(0)));
    assert_eq!(
        frames_of(&from_zero),
        vec![35, 36, 48],
        "with Frame(0) the cut before the window is examined too, which is the \
         defect: the file cannot contain a seam 35 frames before its own start"
    );
}

#[test]
fn a_cut_exactly_on_the_window_start_is_reported_in_timeline_frames() {
    let Some(_ffmpeg) = require_ffmpeg() else {
        return;
    };
    let dir = scratch("gate_window_cut_frame");
    let film = cut_film(&dir);
    let window = render_window(&film, &dir, "window.mkv", Frame(36)..Frame(60));
    let findings = cut_pop_gate(&film, &window, &opts(Frame(36)));
    assert_eq!(
        findings[0].at,
        Some(Frame(36)),
        "`cut_points` is in timeline frames and a cut's reported frame stays in \
         timeline frames whatever the file's origin is; only the seek rebases"
    );
    assert_eq!(
        findings[0].timecode.as_deref(),
        Some("00:00:01:12"),
        "36 frames at 24fps, written as a programme timecode"
    );
}

// ---------------------------------------------------------------------------
// 4. Captions the window never rendered
// ---------------------------------------------------------------------------

/// A 9:16 film with two captions that both breach the TikTok safe area, one
/// ending exactly on frame 24 and one starting at frame 30.
fn caption_film() -> Film {
    let long = "这是一段很长的中文字幕".repeat(6);
    let caption = |id: &str, at: i64, len: i64| {
        let mut c = clip(id, "", 0, len, at);
        c.caption = Some(CaptionBody {
            text: long.clone(),
            style: Some(CaptionStyle {
                position: film_ir::CaptionPosition::Bottom,
                font_size: Some(72),
                ..Default::default()
            }),
        });
        c
    };
    let mut film = Film::new("captions", fps24(), 1080, 1920);
    film.tracks = vec![track(
        "C1",
        TrackKind::Caption,
        vec![caption("k1", 0, 24), caption("k2", 30, 24)],
    )];
    film
}

fn tiktok() -> GateOptions {
    GateOptions {
        profile: *film_gate::profile_by_name("tiktok").expect("tiktok exists"),
        ..Default::default()
    }
}

#[test]
fn a_caption_the_window_never_rendered_is_not_reported() {
    let film = caption_film();

    let whole = caption_gate(&film, &tiktok());
    assert_eq!(
        frames_of(&whole),
        vec![0, 30],
        "both cues breach, and both are in a whole-film render"
    );

    let windowed = caption_gate(
        &film,
        &GateOptions {
            frame_origin: Frame(24),
            ..tiktok()
        },
    );
    assert_eq!(
        frames_of(&windowed),
        vec![30],
        "the cue ending exactly on the window's first frame is not in the file"
    );
    assert_eq!(
        windowed[0].at,
        Some(Frame(30)),
        "a cue's frames come from the IR, so nothing here is rebased — the \
         origin only decides whether the cue is in the file at all"
    );
}

#[test]
fn a_caption_overlapping_the_window_is_reported_even_when_it_starts_before_it() {
    // A cue that starts before the window and runs into it is genuinely part of
    // the delivered pixels, so the gate must not lose it by testing `at`
    // instead of the span.
    let long = "这是一段很长的中文字幕".repeat(6);
    let mut c = clip("k1", "", 0, 40, 20);
    c.caption = Some(CaptionBody {
        text: long,
        style: None,
    });
    let mut film = Film::new("overlap", fps24(), 1080, 1920);
    film.tracks = vec![track("C1", TrackKind::Caption, vec![c])];
    let findings = caption_gate(
        &film,
        &GateOptions {
            frame_origin: Frame(30),
            ..tiktok()
        },
    );
    assert_eq!(
        frames_of(&findings),
        vec![20],
        "20..60 overlaps a window starting at 30"
    );
}

// ---------------------------------------------------------------------------
// 5. The whole-film case must not have moved
// ---------------------------------------------------------------------------

#[test]
fn a_whole_film_render_with_default_options_reports_what_it_reported_before() {
    let Some(_ffmpeg) = require_ffmpeg() else {
        return;
    };
    let dir = scratch("gate_window_whole");
    let film = window_film(&dir);
    let full = render_window(&film, &dir, "full.mkv", Frame(0)..Frame(72));

    // `--profile youtube` is on purpose: its target is -14 LUFS, which is what
    // `AudioTarget::default()` asks for, so the profile-target check introduced
    // with the origin work is silent here and this list is the whole-film list.
    let opts = GateOptions {
        profile: *film_gate::profile_by_name("youtube").expect("youtube exists"),
        frame_origin: Frame(0),
        ..Default::default()
    };
    let report = film_gate::run(&film, &full, &opts).expect("the gates run");

    // `ir` is excluded on purpose: those findings come from film-ir's
    // validator, which none of this work touches, and pinning them would make
    // the list a statement about another crate.
    let summary: Vec<(&str, &str, Option<i64>)> = report
        .findings
        .iter()
        .filter(|f| f.gate != "ir")
        .map(|f| {
            (
                f.gate.as_str(),
                severity_name(f.severity),
                f.at.map(|a| a.0),
            )
        })
        .collect();

    assert_eq!(
        summary,
        vec![
            // The black run at timeline frame 24. Before `frame_origin` this
            // frame came out of `fps.seconds_to_frames(span.start)` with no
            // rebasing; for a whole-film file that arithmetic is already right,
            // which is why this file is the regression guard for the change
            // rather than an accident.
            ("black_frame", "error", Some(24)),
            // Each solid-colour clip is frozen picture, so freezedetect has
            // something real to say, at frames 0 and 24.
            ("freeze_frame", "error", Some(0)),
            ("freeze_frame", "error", Some(24)),
            // No audio stream, so one "could not read" per cut the gate
            // examined. A whole-film file contains both cuts.
            ("cut_pop", "warning", Some(24)),
            ("cut_pop", "warning", Some(48)),
            // Nothing to measure at all: no target was compared, which is why
            // `loudness_platform` does not appear.
            ("loudness", "warning", None),
        ],
        "a whole-film render at the default origin, every media gate. An origin \
         leak, a change to any detector's window, or the platform loudness check \
         firing on its own all show up here."
    );

    // The report has to say what it was held to, or "no freeze fault" and
    // "the freeze gate was asked for an hour" read the same.
    assert_eq!(report.limits.frame_origin, Frame(0));
    assert_eq!(report.limits.profile, "youtube");
    assert_eq!(report.limits.pop_warn, 0.35);
    assert_eq!(report.limits.pop_error, 0.60);
    assert_eq!(report.limits.black_min_secs, 0.10);
    assert_eq!(report.limits.freeze_min_secs, 1.00);
    assert_eq!(report.limits.loudness_tolerance_lu, 1.0);
    assert_eq!(report.limits.run, film_gate::all_gates());
}

#[test]
fn a_whole_film_findings_frame_is_the_expression_it_was_before_the_origin_existed() {
    // The list above pins *which* findings a whole-film render produces. This
    // pins the arithmetic itself, so "byte-identical" is mechanical rather than
    // asserted: the old code reported
    //
    //     Frame(fps.seconds_to_frames(span.start))
    //
    // with no rebasing, and at `Frame(0)` that is exactly what the new code
    // computes. Same expression, same input, same output — so the whole-film
    // path cannot have drifted even if the fixture's list is later regenerated.
    let Some(_ffmpeg) = require_ffmpeg() else {
        return;
    };
    let dir = scratch("gate_window_identity");
    let film = window_film(&dir);
    let full = render_window(&film, &dir, "full.mkv", Frame(0)..Frame(72));
    let fps = film.meta.fps;

    let spans = film_media::detect_black(&full, 0.10).expect("blackdetect runs");
    assert!(
        !spans.is_empty(),
        "the fixture must actually contain a black run"
    );
    let findings = black_gate(&film, &full, &opts(Frame(0))).expect("blackdetect runs");
    assert_eq!(findings.len(), spans.len(), "one finding per detected span");
    for (finding, span) in findings.iter().zip(&spans) {
        assert_eq!(
            finding.at,
            Some(Frame(fps.seconds_to_frames(span.start))),
            "at the default origin the reported frame is the pre-existing \
             expression, read straight off the detector's own output"
        );
        assert!(
            finding
                .message
                .contains(&format!("{:.2}s into the programme", span.start)),
            "and so is the message, which quoted `span.start` before and quotes \
             the rebased value now — identical at origin 0: {}",
            finding.message
        );
    }
}
