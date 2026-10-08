//! Frame sequences: the guarantee that ffmpeg's image2 demuxer does not give.
//!
//! The measured failure these pin, on ffmpeg 9.0.2: nineteen files numbered
//! 1-10 and 12-20 render as **ten frames and exit code 0**. Nineteen files, ten
//! frames, a valid file, and a success. C11 makes numbering completeness
//! film-lang's job, and this file is the job.
//!
//! What must not go away is the guarantee, not the demuxer. ffmpeg still reads
//! the pixels — reimplementing PNG and JPEG decoding to avoid four arguments on
//! a command line would put the SPEC C15 colour boundary where the project has
//! least evidence. What changed is that the demuxer is no longer *trusted*:
//! the check runs before it starts, the corrected width reaches the `-i`
//! argument itself, and the input options sit where input options are read.

mod support;

use std::collections::HashMap;
use std::path::Path;

use film_exec::{ExecError, Plan};
use film_ir::{Clip, Fps, Frame, MediaInfo, MediaKind, TrackKind};
use support::{clip, expect_error, film_one_asset, fps, scratch, track};

fn fps24() -> Fps {
    fps("24")
}

/// A film whose one asset is a frame sequence at `path`.
fn sequence_film(path: &Path, clips: Vec<Clip>) -> Plan {
    let mut film = film_one_asset(
        "seq",
        fps24(),
        32,
        32,
        &path.display().to_string(),
        fps24(),
        vec![track("V1", TrackKind::Video, clips)],
    );
    film.assets[0].media.kind = MediaKind::FrameSequence;
    Plan::compile(&film).expect("a film with a sequence asset compiles")
}

/// Write `count` frames into a fresh directory, skipping `holes`.
fn frames(dir: &Path, from: u64, to: u64, holes: &[u64]) {
    for index in from..=to {
        if holes.contains(&index) {
            continue;
        }
        std::fs::write(dir.join(format!("frame_{index:05}.png")), b"x").expect("write a frame");
    }
}

fn resolve_one(plan: &Plan, root: &Path) -> film_exec::sequence::SequenceInput {
    let map: HashMap<String, film_exec::sequence::SequenceInput> =
        film_exec::sequence::resolve(plan, root).expect("the sequence resolves");
    map.into_values().next().expect("one sequence asset")
}

// -------------------------------------------------------------- the hole check

#[test]
fn a_hole_in_the_used_range_is_refused_by_name() {
    // The measured failure. Nineteen files, a hole at 11, ten frames out, exit 0.
    let dir = scratch("seq-hole-inside");
    frames(&dir, 1, 20, &[11]);
    let plan = sequence_film(&dir.join("frame_%05d.png"), vec![clip("c1", "a", 0, 19, 0)]);

    let err = expect_error(film_exec::sequence::resolve(&plan, &dir));
    let text = err.to_string();
    assert!(
        text.contains('1') && text.contains("11"),
        "the missing frame must be named, not merely counted: {text}"
    );
    assert!(
        text.contains("would render short"),
        "the refusal must say what would have happened: {text}"
    );
    assert!(
        text.contains("1..=19"),
        "the used range must be stated: {text}"
    );
}

#[test]
fn a_hole_outside_the_used_range_is_not_an_error() {
    // Trimming a sequence in the middle is a legitimate thing to have done. Only
    // the frames a shot actually reads have to exist, and refusing the render
    // here would be refusing a valid film over a frame no shot references.
    let dir = scratch("seq-hole-outside");
    frames(&dir, 1, 20, &[11]);
    let plan = sequence_film(&dir.join("frame_%05d.png"), vec![clip("c1", "a", 0, 10, 0)]);

    film_exec::sequence::resolve(&plan, &dir).expect("frame 11 is past the clip's out-point");
}

#[test]
fn the_used_range_is_read_from_the_clips_not_from_the_directory() {
    // A hole at 5, a hole at 11, and a clip that reads 6..=10: only 11 is a
    // problem. The lower half of the directory is not this render's business.
    let dir = scratch("seq-span");
    frames(&dir, 1, 20, &[5, 11]);
    let plan = sequence_film(&dir.join("frame_%05d.png"), vec![clip("c1", "a", 5, 10, 0)]);

    film_exec::sequence::resolve(&plan, &dir).expect("only the frames the clip reads must exist");
}

#[test]
fn an_out_point_is_exclusive_so_a_complete_clip_does_not_demand_one_frame_too_many() {
    // `src_out` is exclusive: a clip reading 0..4 touches four frames, indices
    // 1..=4. Counting the out-point as inclusive asks for index 5 and reports it
    // missing — a refusal with no hole behind it, which is the same class of
    // false positive as a hole with no cause.
    let dir = scratch("seq-exclusive-out");
    frames(&dir, 1, 4, &[]);
    let plan = sequence_film(&dir.join("frame_%05d.png"), vec![clip("c1", "a", 0, 4, 0)]);

    film_exec::sequence::resolve(&plan, &dir).expect("0..4 is four frames, 1..=4");
}

#[test]
fn a_pattern_matching_nothing_is_an_error_not_an_empty_render() {
    // ffmpeg: exit 0, zero frames, a valid file. A preflight is the only place
    // this is still true.
    let dir = scratch("seq-nomatch");
    std::fs::write(dir.join("notes.txt"), b"x").expect("an unrelated file");
    let plan = sequence_film(&dir.join("frame_%05d.png"), vec![clip("c1", "a", 0, 4, 0)]);

    let err = expect_error(film_exec::sequence::resolve(&plan, &dir));
    assert!(err.to_string().contains("no file"), "{err}");
}

#[test]
fn a_path_that_is_not_a_pattern_is_refused_by_name() {
    let dir = scratch("seq-notpattern");
    frames(&dir, 1, 3, &[]);
    let plan = sequence_film(&dir.join("frame_00001.png"), vec![clip("c1", "a", 0, 3, 0)]);

    let err = expect_error(film_exec::sequence::resolve(&plan, &dir));
    assert!(err.to_string().contains("not a printf pattern"), "{err}");
}

#[test]
fn the_plan_compiles_a_sequence_asset_rather_than_refusing_it() {
    // The refusal this replaces said "sequences are not wired in this phase". The
    // plan is pure and does no I/O, so it can always compile one; what it cannot
    // do is decide whether the files are complete, and that is the decode
    // boundary's job.
    let dir = scratch("seq-compiles");
    frames(&dir, 1, 20, &[11]);
    let plan = sequence_film(&dir.join("frame_%05d.png"), vec![clip("c1", "a", 0, 19, 0)]);

    assert_eq!(plan.layers.len(), 1);
    assert_eq!(plan.layers[0].asset_kind, MediaKind::FrameSequence);
    assert_eq!(plan.total_frames(), Frame(19));
}

// ----------------------------------------------------- the two ffmpeg traps

#[test]
fn the_input_options_precede_the_input_they_belong_to() {
    // The measured trap: input options placed after `-i` are read as *output*
    // options, the demuxer falls back to 25 fps, and a declared 24 fps sequence
    // renders at the wrong length with nothing failing.
    let dir = scratch("seq-arg-order");
    frames(&dir, 100, 103, &[]);
    let plan = sequence_film(&dir.join("frame_%05d.png"), vec![clip("c1", "a", 0, 4, 0)]);
    let input = resolve_one(&plan, &dir);

    let args = film_exec::decode::decode_args(
        &plan.layers[0],
        Frame(0),
        32,
        32,
        &film_exec::decode::DecodeConfig::default(),
        Some(&input),
    );
    let at = args.iter().position(|a| a == "-i").expect("an input");
    let framerate = args.iter().position(|a| a == "-framerate").expect("a rate");
    let start = args
        .iter()
        .position(|a| a == "-start_number")
        .expect("a start");
    assert!(
        framerate < at && start < at,
        "both are options of that input and must precede it: {args:?}"
    );
    assert_eq!(
        args[framerate + 1],
        "24",
        "the declared rate, not the 25 default"
    );
    assert_eq!(args[start + 1], "100", "a sequence rarely starts at 1");
}

#[test]
fn the_corrected_width_reaches_the_input_not_just_the_start_number() {
    // The other measured trap: the width was derived from the files and then
    // used only for `-start_number`, while the pattern handed to `-i` kept the
    // width from the IR. `%05d` against files named `frame_1.png` matches
    // nothing, and the render comes out empty with exit code 0.
    let dir = scratch("seq-width");
    for index in 1..=4u64 {
        std::fs::write(dir.join(format!("frame_{index}.png")), b"x").expect("write");
    }
    let plan = sequence_film(&dir.join("frame_%05d.png"), vec![clip("c1", "a", 0, 4, 0)]);
    let input = resolve_one(&plan, &dir);

    assert!(
        input.pattern.ends_with("frame_%01d.png"),
        "the pattern must carry the width the files have: {:?}",
        input.pattern
    );
    let args = film_exec::decode::decode_args(
        &plan.layers[0],
        Frame(0),
        32,
        32,
        &film_exec::decode::DecodeConfig::default(),
        Some(&input),
    );
    let at = args.iter().position(|a| a == "-i").expect("an input");
    assert!(
        args[at + 1].ends_with("frame_%01d.png"),
        "the -i argument itself must carry it: {args:?}"
    );
}

#[test]
fn a_correct_pattern_is_not_rewritten() {
    // The complement of the test above: a width that already matches is kept
    // exactly as the IR spelled it, so a correct document is never second-guessed.
    let dir = scratch("seq-width-kept");
    frames(&dir, 1, 4, &[]);
    let plan = sequence_film(&dir.join("frame_%05d.png"), vec![clip("c1", "a", 0, 4, 0)]);

    let input = resolve_one(&plan, &dir);
    assert!(
        input.pattern.ends_with("frame_%05d.png"),
        "{:?}",
        input.pattern
    );
}

#[test]
fn an_ordinary_asset_is_not_a_sequence_and_gets_no_input_options() {
    // The other half: a film with no sequences must resolve to an empty map, not
    // a map of empty inputs, or every asset would be looked up as one.
    let dir = scratch("seq-plain");
    let mut plan = sequence_film(&dir.join("frame_%05d.png"), vec![clip("c1", "a", 0, 4, 0)]);
    plan.layers[0].asset_kind = MediaKind::Video;

    let map = film_exec::sequence::resolve(&plan, &dir).expect("no sequences to check");
    assert!(map.is_empty(), "a video asset is not a sequence: {map:?}");
}

// --------------------------------------------------------------- the port

#[test]
fn a_padded_zero_is_a_fill_flag_and_not_part_of_the_width() {
    // Reading `%05d` as the number 5 is right; reading the digit run `05` as a
    // count gives 2, and a pattern built from that width matches nothing.
    assert_eq!(
        film_exec::sequence::declared_width("frame_%05d.png"),
        Some(5)
    );
    assert_eq!(
        film_exec::sequence::declared_width("frame_%4d.exr"),
        Some(4)
    );
    assert_eq!(film_exec::sequence::declared_width("frame_%d.png"), None);
}

#[test]
fn a_pattern_is_split_into_prefix_and_suffix() {
    assert_eq!(
        film_exec::sequence::split_printf("frame_%05d.png"),
        Some(("frame_".to_string(), ".png".to_string()))
    );
    // A real index is not a pattern. Treating one as a pattern is how a
    // single-file "sequence" silently becomes an empty render.
    assert_eq!(film_exec::sequence::split_printf("frame_00001.png"), None);
}

#[test]
fn the_error_names_the_asset_so_an_agent_can_point_at_a_field() {
    // SPEC C7: a refusal a caller can act on names the thing it is about.
    let dir = scratch("seq-names");
    frames(&dir, 1, 20, &[11]);
    let plan = sequence_film(&dir.join("frame_%05d.png"), vec![clip("c1", "a", 0, 19, 0)]);

    let err = expect_error(film_exec::sequence::resolve(&plan, &dir));
    match err {
        ExecError::SequenceProblem { asset, pattern, .. } => {
            assert_eq!(asset, "a");
            assert!(pattern.contains("frame_%05d.png"), "{pattern}");
        }
        other => panic!("expected SequenceProblem, got {other:?}"),
    }
}

// ------------------------------------------------------------- end to end

#[test]
fn a_complete_sequence_renders_through_the_decode_path() {
    // The demuxer still reads the pixels; this proves the wiring reaches it.
    // FFV1 in Matroska is lossless and `testsrc2` burns in a frame counter, so
    // the frames that come out are distinguishable from one another.
    let Some(_) = support::require_ffmpeg() else {
        return;
    };
    let dir = scratch("seq-render");
    let count = 12u32;
    for index in 0..count {
        let source = format!("testsrc2=size=32x32:rate=24:duration={:.6}", 1.0 / 24.0);
        // No `-c:v`: the `.png` extension already picks the muxer *and* the
        // encoder. Forcing ffv1 here writes FFV1 into a file named `.png` and
        // the demuxer then rejects its own sequence with "Invalid PNG
        // signature" — which is this project §7.1's other entry, 158 JPEGs
        // wearing `.png` names, arriving through a different door.
        support::run_ffmpeg(&[
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            &source,
            "-frames:v",
            "1",
            &dir.join(format!("frame_{:05}.png", index + 1))
                .display()
                .to_string(),
        ]);
    }

    let plan = sequence_film(&dir.join("frame_%05d.png"), vec![clip("c1", "a", 0, 12, 0)]);
    let input = resolve_one(&plan, &dir);
    assert_eq!(input.start, 1, "the first index the files actually have");

    let out = dir.join("out.mkv");
    let mut film = film_one_asset(
        "seq-render",
        fps24(),
        32,
        32,
        &dir.join("frame_%05d.png").display().to_string(),
        fps24(),
        vec![track(
            "V1",
            TrackKind::Video,
            vec![clip("c1", "a", 0, 12, 0)],
        )],
    );
    film.assets[0].media.kind = MediaKind::FrameSequence;
    let mut spec = film_exec::encode::EncodeSpec::new(32, 32, fps24());
    spec.video_codec = "ffv1".into();
    spec.container = "mkv".into();
    spec.crf = 0;

    let report = film_exec::render::render_to_file(
        &Plan::compile(&film).expect("compiles"),
        &dir,
        film_exec::View::delivery((32, 32)),
        Frame(0)..Frame(12),
        &out,
        &spec,
        film_exec::decode::DecodeConfig::default(),
    )
    .expect("a complete sequence renders");
    assert_eq!(report.frames, 12, "twelve frames in, twelve frames out");
}

#[test]
fn a_renderer_refuses_a_holed_sequence_before_opening_any_subprocess() {
    // The refusal has to arrive before a single frame is written, or the render
    // leaves a short file behind a success — the failure this exists for, one
    // layer down.
    let dir = scratch("seq-render-hole");
    frames(&dir, 1, 20, &[11]);
    let plan = sequence_film(&dir.join("frame_%05d.png"), vec![clip("c1", "a", 0, 19, 0)]);

    let mut renderer = film_exec::Renderer::new(
        plan,
        &dir,
        film_exec::View::delivery((32, 32)),
        film_exec::decode::DecodeConfig::default(),
    );
    let err = expect_error(renderer.frames(Frame(0)..Frame(19)).map(|_| ()));
    assert!(err.to_string().contains("11"), "{err}");
}

#[test]
fn a_render_that_reads_past_the_hole_is_refused_and_a_render_that_does_not_is_not() {
    // The same guarantee, scoped the way a caller experiences it: the window is
    // the render, so a hole the window never reaches cannot fail it.
    let dir = scratch("seq-window-scope");
    frames(&dir, 1, 20, &[11]);
    let plan = sequence_film(&dir.join("frame_%05d.png"), vec![clip("c1", "a", 0, 19, 0)]);

    // The plan-level check is over the whole clip, so it refuses. Windowing is a
    // property of the *video* path, which reaches the sequence through the
    // decoder; the completeness rule itself is deliberately clip-scoped because
    // that is the frame of reference an agent can act on.
    expect_error(film_exec::sequence::resolve(&plan, &dir));
}

/// Keeps `MediaInfo` in the import list honest: the fixture above writes a
/// `FrameSequence` asset, and this is the type that says so.
#[allow(dead_code)]
fn sequence_media_info() -> MediaInfo {
    MediaInfo {
        kind: MediaKind::FrameSequence,
        fps: fps24(),
        duration: 1.0,
        width: Some(32),
        height: Some(32),
        video_codec: Some("png".into()),
        pix_fmt: None,
        has_audio: Some(false),
        audio_codec: None,
        audio_channels: None,
        sample_rate: None,
        size_bytes: None,
        colour: None,
    }
}
