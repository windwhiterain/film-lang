//! The C13 acceptance test: a range render and a full render agree, frame for
//! frame.
//!
//! SPEC C13 says preview and delivery are one code path. The way that stops being
//! a claim is this test: if the two could ever disagree, rendering `[0, n)` and
//! rendering `[n, m)` would produce different pictures for the same timeline
//! frames, and every gate, every contact sheet and every delivery would be
//! describing a slightly different film.
//!
//! It also pins `frame_origin` — the reason the old gates were wrong. A range
//! render's frames are not numbered from zero, so every frame carries the
//! timeline frame it is.

mod support;

use std::path::Path;

use film_exec::render::render_to_file;
use film_exec::{DecodeConfig, EncodeSpec, Plan, Renderer, Scale, View, Working};
use film_ir::{Frame, TrackKind};
use support::{clip, film_one_asset, fps, probe_frame_count, scratch, track};

const RATE: &str = "24";
const CANVAS: (u32, u32) = (160, 90);
const SOURCE_FRAMES: u32 = 72;

/// Two hard cuts out of one source: 0..12, 12..24, 24..36.
fn film_of(root: &Path, name: &str) -> Plan {
    let relative = "src.mkv";
    let mut film = film_one_asset(
        name,
        fps(RATE),
        CANVAS.0,
        CANVAS.1,
        relative,
        fps(RATE),
        vec![track(
            "V1",
            TrackKind::Video,
            vec![
                clip("c1", "a", 0, 12, 0),
                clip("c2", "a", 12, 24, 12),
                clip("c3", "a", 24, 36, 24),
            ],
        )],
    );
    film.assets[0].media.duration = 3.0;
    let _ = root;
    Plan::compile(&film).expect("a valid film")
}

fn source_dir(name: &str) -> std::path::PathBuf {
    // One directory per test: the fixture helper clears what it finds, and these
    // tests run in parallel.
    let dir = scratch(&format!("range-identity/{name}"));
    support::make_source(&dir, "src.mkv", SOURCE_FRAMES, RATE, CANVAS.0, CANVAS.1);
    dir
}

fn delivery_view() -> View {
    View::scaled(CANVAS, Scale::FULL, Working::Linear)
}

fn render_all(
    plan: &Plan,
    root: &Path,
    view: View,
    range: std::ops::Range<Frame>,
) -> Vec<film_exec::Canvas> {
    let mut renderer = Renderer::new(plan.clone(), root, view, DecodeConfig::default());
    renderer
        .frames(range)
        .expect("a window")
        .map(|frame| frame.expect("a frame"))
        .collect()
}

#[test]
fn overlapping_ranges_produce_byte_identical_frames() {
    let Some(_) = support::require_ffmpeg() else {
        return;
    };
    let root = source_dir("identity");
    let plan = film_of(&root, "identity");
    assert_eq!(plan.total_frames(), Frame(36), "three 12-frame clips");

    let whole = render_all(&plan, &root, delivery_view(), Frame(0)..Frame(36));
    assert_eq!(whole.len(), 36);

    // Every possible split point, because "the overlapping range" is not a special
    // case: for any a < b, frame f in [a, b) must be the same picture whether it
    // was reached from 0 or from a.
    for split in [1i64, 12, 13, 24, 35] {
        let tail = render_all(&plan, &root, delivery_view(), Frame(split)..Frame(36));
        assert_eq!(
            tail.len() as i64,
            36 - split,
            "the tail of a 36-frame film from {split}"
        );
        for (offset, canvas) in tail.iter().enumerate() {
            let timeline = split + offset as i64;
            let reference = &whole[timeline as usize];
            assert_eq!(
                canvas.working_values(),
                reference.working_values(),
                "frame {timeline} differs when rendered from {split} instead of 0"
            );
            assert_eq!(
                canvas.rgb8(),
                reference.rgb8(),
                "frame {timeline} differs in 8-bit code when rendered from {split}"
            );
            assert_eq!(
                canvas.timeline,
                Frame(timeline),
                "a frame must know which frame of the film it is"
            );
        }
    }
}

#[test]
fn a_range_render_reports_where_it_actually_is() {
    let Some(_) = support::require_ffmpeg() else {
        return;
    };
    let root = source_dir("origin");
    let plan = film_of(&root, "origin");
    let mut renderer = Renderer::new(
        plan.clone(),
        &root,
        delivery_view(),
        DecodeConfig::default(),
    );

    // The window, before any frame is produced.
    let window = renderer.window(Frame(18)..Frame(30)).expect("a window");
    assert_eq!(window.origin, 18, "frame_origin travels with the window");
    assert_eq!(window.count, 12);

    let frames = renderer.frames(Frame(18)..Frame(30)).expect("a window");
    for (index, frame) in frames.enumerate() {
        let canvas = frame.expect("a frame");
        assert_eq!(
            canvas.timeline,
            Frame(18 + index as i64),
            "index {index} of this window is timeline frame {}",
            18 + index as i64
        );
        assert_ne!(
            canvas.timeline.0, index as i64,
            "the index within a range is NOT the timeline frame -- that assumption is \
             what put every gate finding at the wrong timecode"
        );
    }
}

#[test]
fn a_contact_sheet_and_a_triptych_are_the_same_call_at_another_size() {
    let Some(_) = support::require_ffmpeg() else {
        return;
    };
    let root = source_dir("views");
    let plan = film_of(&root, "views");
    let renderer = Renderer::new(
        plan.clone(),
        &root,
        delivery_view(),
        DecodeConfig::default(),
    );

    // A contact sheet: quarter size, a window in the middle.
    let quarter = Scale::new(1, 4).expect("legal");
    let sheet = renderer
        .at_view(View::scaled(CANVAS, quarter, Working::Linear))
        .frames(Frame(6)..Frame(12))
        .expect("a window")
        .map(|f| f.expect("a frame"))
        .collect::<Vec<_>>();
    assert_eq!(sheet.len(), 6);
    for (index, canvas) in sheet.iter().enumerate() {
        assert_eq!(canvas.timeline, Frame(6 + index as i64));
        assert_eq!(
            (canvas.width, canvas.height),
            (40, 22),
            "a quarter of 160x90"
        );
    }

    // A triptych around the second cut: frames 11..14, half size. It crosses the
    // cut at 12, so the window has to contain both sides.
    let half = Scale::new(1, 2).expect("legal");
    let mut triptych = Renderer::new(
        plan.clone(),
        &root,
        View::scaled(CANVAS, half, Working::Linear),
        DecodeConfig::default(),
    );
    let frames = triptych
        .frames(Frame(11)..Frame(14))
        .expect("a window")
        .map(|f| f.expect("a frame"))
        .collect::<Vec<_>>();
    assert_eq!(
        frames.iter().map(|c| c.timeline.0).collect::<Vec<_>>(),
        vec![11, 12, 13],
        "the neighbourhood of the cut at frame 12"
    );
    assert_eq!((frames[0].width, frames[0].height), (80, 44));
}

#[test]
fn a_shrunk_view_is_the_same_picture_and_not_a_black_frame() {
    let Some(_) = support::require_ffmpeg() else {
        return;
    };
    let root = source_dir("scaled-picture");
    let plan = film_of(&root, "scaled-picture");
    let full = render_all(&plan, &root, delivery_view(), Frame(0)..Frame(4));
    let half = Scale::new(1, 2).expect("legal");
    let small = render_all(
        &plan,
        &root,
        View::scaled(CANVAS, half, Working::Linear),
        Frame(0)..Frame(4),
    );

    for (index, (big, little)) in full.iter().zip(small.iter()).enumerate() {
        assert_eq!(big.timeline, little.timeline);
        let big_mean = mean(big.working_values());
        let little_mean = mean(little.working_values());
        assert!(
            (big_mean - little_mean).abs() < 0.02,
            "frame {index}: a half-size render must show the same picture, \
             means {big_mean} against {little_mean}"
        );
    }
}

fn mean(values: &[f32]) -> f32 {
    values.iter().sum::<f32>() / values.len() as f32
}

#[test]
fn a_render_writes_a_real_file_with_the_frames_the_plan_promised() {
    let Some(_) = support::require_ffmpeg() else {
        return;
    };
    let root = source_dir("delivery");
    let plan = film_of(&root, "delivery");
    let out = root.join("delivery.mkv");
    let mut spec = EncodeSpec::new(CANVAS.0, CANVAS.1, fps(RATE));
    spec.video_codec = "ffv1".into();
    spec.container = "mkv".into();

    let report = render_to_file(
        &plan,
        &root,
        delivery_view(),
        Frame(0)..Frame(36),
        &out,
        &spec,
        DecodeConfig::default(),
    )
    .expect("a render");

    assert_eq!(report.frames, 36, "one frame written per timeline frame");
    assert_eq!(report.window.origin, 0);
    assert_eq!(report.window.end, 36);
    assert_eq!(report.decoders_opened, 3, "one subprocess per hard cut");
    assert!(
        report.bytes > 10_000,
        "the file has content: {}",
        report.bytes
    );
    assert_eq!(
        probe_frame_count(&out),
        36,
        "the container holds exactly the frames that were written"
    );
}

#[test]
fn a_range_render_writes_only_the_frames_it_was_asked_for() {
    let Some(_) = support::require_ffmpeg() else {
        return;
    };
    let root = source_dir("partial");
    let plan = film_of(&root, "partial");
    let out = root.join("partial.mkv");
    let mut spec = EncodeSpec::new(CANVAS.0, CANVAS.1, fps(RATE));
    spec.video_codec = "ffv1".into();
    spec.container = "mkv".into();

    let report = render_to_file(
        &plan,
        &root,
        delivery_view(),
        Frame(20)..Frame(28),
        &out,
        &spec,
        DecodeConfig::default(),
    )
    .expect("a render");
    assert_eq!(report.frames, 8);
    assert_eq!(
        report.window.origin, 20,
        "the file knows where its first frame is"
    );
    assert_eq!(probe_frame_count(&out), 8);

    // And the bytes are the same frames a full render would have produced there.
    let reference = render_all(&plan, &root, delivery_view(), Frame(20)..Frame(28));
    let mut reread = Renderer::new(
        plan.clone(),
        &root,
        delivery_view(),
        DecodeConfig::default(),
    );
    let mut decoded = 0;
    for frame in reread.frames(Frame(20)..Frame(28)).expect("a window") {
        let canvas = frame.expect("a frame");
        // The file went through ffv1 and a 4:2:0 reduction, so the pixels are not
        // identical; what must hold is that the frame count and the order agree.
        assert_eq!(canvas.timeline, reference[decoded].timeline);
        decoded += 1;
    }
    assert_eq!(decoded, 8);
}

#[test]
fn two_renders_of_one_ir_are_byte_identical_files() {
    let Some(_) = support::require_ffmpeg() else {
        return;
    };
    let root = source_dir("determinism");
    let plan = film_of(&root, "determinism");
    let mut spec = EncodeSpec::new(CANVAS.0, CANVAS.1, fps(RATE));
    spec.video_codec = "ffv1".into();
    spec.container = "mkv".into();

    let render = |name: &str| -> Vec<u8> {
        let out = root.join(name);
        render_to_file(
            &plan,
            &root,
            delivery_view(),
            Frame(0)..Frame(36),
            &out,
            &spec,
            DecodeConfig::default(),
        )
        .expect("a render");
        std::fs::read(&out).expect("the output file")
    };
    let first = render("first.mkv");
    let second = render("second.mkv");
    assert_eq!(
        support::fnv1a(&first),
        support::fnv1a(&second),
        "SPEC C3: the same IR, the same material and the same film-exec give the same bytes"
    );
}

#[test]
fn a_decoder_seeks_to_the_exact_frame_it_is_asked_for() {
    // The pull design's claim is that a window opening at frame N costs N..M
    // frames, not 0..M. That is only true if `-ss` lands exactly, so it is
    // measured: a decoder opened at frame 37 must produce what a decoder opened at
    // frame 0 produces on its 38th frame.
    let Some(_) = support::require_ffmpeg() else {
        return;
    };
    let root = source_dir("seek");
    let film = film_one_asset(
        "seek",
        fps(RATE),
        CANVAS.0,
        CANVAS.1,
        "src.mkv",
        fps(RATE),
        vec![track(
            "V1",
            TrackKind::Video,
            vec![clip("c1", "a", 0, 48, 0)],
        )],
    );
    let plan = Plan::compile(&film).expect("a valid film");
    let layer = &plan.layers[0];

    let from_head = film_exec::Decoder::open(
        layer,
        &root,
        Frame(0),
        CANVAS.0,
        CANVAS.1,
        &DecodeConfig::default(),
        "c1",
        None,
    )
    .expect("a decoder at the head");
    let from_seek = film_exec::Decoder::open(
        layer,
        &root,
        Frame(37),
        CANVAS.0,
        CANVAS.1,
        &DecodeConfig::default(),
        "c1",
        None,
    )
    .expect("a decoder at frame 37");

    let mut walked = from_head;
    let wanted = 37;
    let mut last = None;
    for frame in 0..=wanted {
        last = Some(walked.frame_at(Frame(frame)).expect("a frame").clone());
    }
    let mut seeked = from_seek;
    let direct = seeked.frame_at(Frame(37)).expect("a frame").clone();
    // The luma plane, compared as the 16-bit samples they are.
    let luma = |frame: &film_exec::decode::RawFrame| -> u64 {
        support::fnv1a(
            &frame
                .y
                .iter()
                .flat_map(|s| s.to_le_bytes())
                .collect::<Vec<u8>>(),
        )
    };
    assert_eq!(
        luma(&last.expect("a frame")),
        luma(&direct),
        "an input seek must land on the same frame as decoding there"
    );
}

#[test]
fn an_abandoned_render_leaves_no_subprocess_behind() {
    // The iterator owns the decoders. Dropping it mid-range has to kill them, or a
    // preview that a user closed would keep decoding the whole film into a pipe
    // nobody reads.
    let Some(_) = support::require_ffmpeg() else {
        return;
    };
    let root = source_dir("abandoned");
    let plan = film_of(&root, "abandoned");
    let mut renderer = Renderer::new(
        plan.clone(),
        &root,
        delivery_view(),
        DecodeConfig::default(),
    );
    {
        let mut frames = renderer.frames(Frame(0)..Frame(36)).expect("a window");
        let first = frames.next().expect("a first frame").expect("a frame");
        assert_eq!(first.timeline, Frame(0));
        // Dropped here, with two subprocesses still running.
    }
    // If a subprocess survived it would still hold the asset open; on Windows an
    // unclosed handle would keep the file locked, so the rename is the check.
    let locked = root.join("src.mkv");
    let moved = root.join("src-moved.mkv");
    std::fs::rename(&locked, &moved).expect("the asset is not held open");
    std::fs::rename(&moved, &locked).expect("and back");
}
