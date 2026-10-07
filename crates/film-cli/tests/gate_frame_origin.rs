//! The window origin must reach the gate, and the prose must stop asking the
//! reader to do the arithmetic.
//!
//! # The defect this file exists for
//!
//! `GateOptions::frame_origin` is the timeline frame a gated file's first frame
//! carries. `film-lang look draft` renders an arbitrary range, prints that
//! number, and — until this change — told the agent in prose to add it to every
//! finding by hand. The library was fixed; the command line could not receive
//! the value, so the fix was unreachable from the only place an agent lives.
//!
//! The prose was a defect in its own right, and a worse one once the flag
//! existed: it would have instructed an agent to add an origin to findings that
//! already carried it, producing a timecode wrong by exactly the origin. That
//! is the silent wrong answer this project exists to prevent, so the note is
//! pinned here as well as the flag.
//!
//! | # | claim |
//! |---|---|
//! | 1 | `--frame-origin` reaches the gates: the finding moves by exactly that many frames |
//! | 2 | it appears in the report's `limits`, so "it passed" is checkable |
//! | 3 | a window gated with its true origin names the same frame a full render does |
//! | 4 | without the flag the answer is the one the flag exists to correct, and is still `Frame(0)` |
//! | 5 | a value that is not a whole number of frames is an error naming the flag |
//! | 6 | a negative origin is an error naming the flag |
//! | 7 | the draft payload still carries `frame_origin`, and no longer asks the reader to add it |

mod support;

use std::process::Output;

use support::{
    asset, clip, document_of, json_of, make_solid, minimal_film, require_ffmpeg, run, scratch,
    text_of, track, write_bytes,
};

fn s(p: &std::path::Path) -> &str {
    p.to_str().expect("fixture paths are UTF-8")
}

/// Where a gate report lives in the payload.
///
/// A passing gate prints the report at the top level and a failing one nests it
/// under `context` (see `Out::fail`). These tests care about the report, not
/// about which channel the verdict came back on.
fn report_of(out: &Output) -> serde_json::Value {
    let payload = json_of(out);
    if payload.get("limits").is_some() {
        payload
    } else {
        payload["context"].clone()
    }
}

fn origin_in(report: &serde_json::Value) -> i64 {
    report["limits"]["frame_origin"]
        .as_i64()
        .unwrap_or_else(|| panic!("the report does not name the origin it was held to: {report}"))
}

/// The frames a gate named, in order, for one named gate.
fn frames_of(report: &serde_json::Value, gate: &str) -> Vec<i64> {
    report["findings"]
        .as_array()
        .expect("findings are an array")
        .iter()
        .filter(|f| f["gate"] == gate)
        .filter_map(|f| f["at"].as_i64())
        .collect()
}

/// White / black / white, 24 frames each at timeline 0, 24 and 48, 24 fps.
///
/// The black run sits at frames 24..48 and lies entirely inside the window
/// these tests render, which is what makes claim 3 a comparison rather than a
/// coincidence.
fn window_film(dir: &std::path::Path) -> std::path::PathBuf {
    make_solid(dir, "white.mkv", 24, "white");
    make_solid(dir, "black.mkv", 24, "black");
    let mut film = minimal_film();
    film.meta.name = "window".into();
    // Lossless and CPU-only, so a finding under test is the fixture's and not a
    // codec's, and so the test does not depend on which encoder this machine
    // happens to have a working driver for. `encoder` is what ffmpeg is given,
    // and the default is `h264_nvenc`; `None` is what lets the codec above stand.
    film.output.video_codec = "ffv1".into();
    film.output.encoder = None;
    film.output.container = "mkv".into();
    film.output.crf = 0;
    film.tracks = vec![track(vec![
        clip("c1", "w", 0, 24, 0),
        clip("c2", "b", 0, 24, 24),
        clip("c3", "w", 0, 24, 48),
    ])];
    film.assets = vec![asset("w", "white.mkv"), asset("b", "black.mkv")];
    let path = dir.join("project.film");
    write_bytes(&path, document_of(&film).as_bytes());
    path
}

/// Render a range through `look draft`, and return the file and the origin it
/// reported.
///
/// This is the round trip the command line is meant to support: `look draft`
/// renders the window and names where it starts, and `gate` is then told that
/// same number.
fn draft(
    dir: &std::path::Path,
    film: &std::path::Path,
    name: &str,
    from: &str,
    to: &str,
) -> (std::path::PathBuf, i64) {
    let out = dir.join(name);
    let rendered = run(&[
        "--path",
        s(film),
        "look",
        "draft",
        "--from",
        from,
        "--to",
        to,
        "--out",
        s(&out),
    ]);
    assert!(
        rendered.status.success(),
        "`look draft {from}..{to}` did not render:\n{}",
        text_of(&rendered)
    );
    let origin = json_of(&rendered)["frame_origin"]
        .as_i64()
        .expect("the draft payload names the frame it starts at");
    (out, origin)
}

fn gate(film: &std::path::Path, file: &std::path::Path, frame_origin: Option<&str>) -> Output {
    let mut args = vec![
        "--path",
        s(film),
        "gate",
        "--output",
        s(file),
        "--only",
        "black_frame",
    ];
    if let Some(origin) = frame_origin {
        args.push("--frame-origin");
        args.push(origin);
    }
    run(&args)
}

#[test]
fn a_window_gated_with_its_true_origin_names_the_frame_a_full_render_names() {
    if !require_ffmpeg() {
        return;
    }
    let dir = scratch("origin_window");
    let film = window_film(&dir);

    let (full, full_origin) = draft(&dir, &film, "full.mkv", "0", "72");
    let (window, window_origin) = draft(&dir, &film, "window.mkv", "12", "60");
    assert_eq!(full_origin, 0, "the whole programme starts at frame 0");
    assert_eq!(window_origin, 12, "the window starts at frame 12");

    // Claim 1 and 3: the same fault, in the same place in the programme,
    // whichever file it was found in.
    let whole = report_of(&gate(&film, &full, None));
    let windowed = report_of(&gate(&film, &window, Some("12")));

    assert_eq!(
        origin_in(&windowed),
        12,
        "the report must name the window it was held to"
    );
    assert_eq!(
        frames_of(&windowed, "black_frame"),
        frames_of(&whole, "black_frame"),
        "a window gated in programme time must agree with a full render of the \
         same region; the black run is at timeline frame 24 either way"
    );
    assert_eq!(
        frames_of(&windowed, "black_frame"),
        vec![24],
        "and that frame is 24: the black run's own start, not the window's"
    );
}

#[test]
fn without_the_flag_the_report_says_frame_zero_and_means_it() {
    if !require_ffmpeg() {
        return;
    }
    let dir = scratch("origin_absent");
    let film = window_film(&dir);
    let (window, _) = draft(&dir, &film, "window.mkv", "12", "60");

    let report = report_of(&gate(&film, &window, None));

    assert_eq!(
        origin_in(&report),
        0,
        "an absent flag is the whole programme, which is what `run` always renders"
    );
    assert_eq!(
        frames_of(&report, "black_frame"),
        vec![12],
        "this is the wrong answer the flag exists to correct, pinned so that \
         adding the flag is visibly a change and not a no-op"
    );
}

/// The refusal a bad `--frame-origin` must produce.
///
/// The absence of "unexpected argument" is the load-bearing part: an unknown
/// flag also exits non-zero and also prints `--frame-origin`, so without this
/// every one of these tests would pass against a flag that does not exist.
fn assert_flag_value_error(out: &Output, value: &str) {
    let text = text_of(out);
    assert!(
        !text.contains("unexpected argument"),
        "`--frame-origin {value}` was refused as an unknown flag rather than as a \
         bad value; the flag itself is missing:\n{text}"
    );
    assert!(
        !out.status.success(),
        "`--frame-origin {value}` was accepted and became a Frame(0):\n{text}"
    );
    assert!(
        text.contains("--frame-origin"),
        "the error must name the flag that was wrong:\n{text}"
    );
}

#[test]
fn a_value_that_is_not_a_whole_number_of_frames_names_the_flag() {
    let dir = scratch("origin_not_a_number");
    let film = dir.join("project.film");
    write_bytes(&film, document_of(&minimal_film()).as_bytes());
    let missing = dir.join("does-not-exist.mkv");

    // A timecode and a seconds value are refused too, and deliberately: the
    // flag takes a frame, because that is the unit `look draft` prints, and a
    // second syntax for a number that is copied from somewhere else is a second
    // way to be quietly wrong.
    for bad in ["abc", "12.5", "00:00:00:12", "12s", ""] {
        assert_flag_value_error(&gate(&film, &missing, Some(bad)), bad);
    }
}

#[test]
fn a_negative_origin_names_the_flag() {
    let dir = scratch("origin_negative");
    let film = dir.join("project.film");
    write_bytes(&film, document_of(&minimal_film()).as_bytes());

    let out = gate(&film, &dir.join("does-not-exist.mkv"), Some("-1"));
    assert_flag_value_error(&out, "-1");
    assert!(
        json_of(&out)["kind"] == "usage",
        "a value outside the domain is a usage error, not a gate verdict:\n{}",
        text_of(&out)
    );
}

#[test]
fn the_draft_payload_names_the_flag_instead_of_asking_the_reader_to_add_it() {
    if !require_ffmpeg() {
        return;
    }
    let dir = scratch("origin_note");
    let film = window_film(&dir);
    let out = dir.join("window.mkv");

    let rendered = run(&[
        "--path",
        s(&film),
        "look",
        "draft",
        "--from",
        "12",
        "--to",
        "60",
        "--out",
        s(&out),
    ]);
    assert!(rendered.status.success(), "{}", text_of(&rendered));
    let payload = json_of(&rendered);

    assert_eq!(
        payload["frame_origin"],
        serde_json::json!(12),
        "the number the flag takes is the number this payload prints"
    );

    let note = payload["note"]
        .as_str()
        .expect("the payload still carries a note");
    assert!(
        !note.contains("add `frame_origin`"),
        "the note still tells the reader to do the arithmetic the flag now does, \
         which double-counts the origin into every finding: {note}"
    );
    assert!(
        note.contains("--frame-origin"),
        "the note must name the flag that receives the number: {note}"
    );
}
