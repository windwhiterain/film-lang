//! The plan: a pure, serialisable compilation of the IR.
//!
//! Pinned here:
//!
//! * z-order comes from track order, not from "the first video track" — the habit
//!   the old renderer had, which meant a second video track was invisible.
//! * Compilation touches no file. A plan for a film whose assets do not exist
//!   compiles, which is what makes `--plan-only` a dry run.
//! * Anything this phase does not implement is an error. A dissolve that silently
//!   became a hard cut, or a motion curve that quietly did nothing, is the defect
//!   class this project exists to stop.

mod support;

use film_exec::{ExecError, Plan};
use film_ir::{Clip, Frame, TrackKind, Transition};
use support::{clip, film_one_asset, fps, track, track_ordered};

fn fps24() -> film_ir::Fps {
    fps("24")
}

#[test]
fn z_order_is_track_order_not_the_first_video_track() {
    // Three tracks, three clips, all at frame 0. The old renderer took the track
    // with the most clips and rendered that one; this must keep all three, painted
    // in declared order.
    //
    // The `zs` below are [0, 1, 2] both before and after `order` existed, and
    // that is the point: the fixture states the same stack and gets the same
    // numbers out. What the new assertion is *for* is the reason - `ir_surface`
    // is where the stack is deliberately written out of order to show that `z`
    // comes from the declaration and not from the file.
    let film = film_one_asset(
        "z",
        fps24(),
        64,
        64,
        "src.mkv",
        fps24(),
        vec![
            track_ordered(
                "V1",
                TrackKind::Video,
                0,
                vec![clip("bottom", "a", 0, 24, 0)],
            ),
            track_ordered(
                "V2",
                TrackKind::Video,
                1,
                vec![clip("middle", "a", 0, 24, 0)],
            ),
            track_ordered("V3", TrackKind::Video, 2, vec![clip("top", "a", 0, 24, 0)]),
        ],
    );
    let plan = Plan::compile(&film).expect("a valid film");
    assert_eq!(
        plan.layers.len(),
        3,
        "every video track contributes a layer"
    );
    let ids: Vec<&str> = plan.layers.iter().map(|l| l.clip_id.as_str()).collect();
    assert_eq!(ids, vec!["bottom", "middle", "top"]);
    let zs: Vec<u32> = plan.layers.iter().map(|l| l.z).collect();
    assert_eq!(zs, vec![0, 1, 2]);
    assert_eq!(plan.total_frames(), Frame(24));
}

#[test]
fn compilation_touches_no_files() {
    // Every asset path here does not exist. A plan is a pure function of the IR,
    // so this must compile — otherwise `--plan-only` would be a test of whether
    // somebody happened to leave the footage on this machine.
    let film = film_one_asset(
        "pure",
        fps24(),
        64,
        64,
        "no/such/file.mkv",
        fps24(),
        vec![track(
            "V1",
            TrackKind::Video,
            vec![clip("c1", "a", 0, 24, 0)],
        )],
    );
    let plan = Plan::compile(&film).expect("a plan does not need the file");
    assert_eq!(
        plan.layers[0].asset_path, "no/such/file.mkv",
        "the path is kept verbatim"
    );
    assert_eq!(plan.canvas, (64, 64));
    assert_eq!(
        plan.working,
        film_exec::plan::Working::Linear,
        "SPEC §3's default"
    );
}

#[test]
fn a_plan_round_trips_through_json() {
    let film = film_one_asset(
        "json",
        fps("24000/1001"),
        1280,
        720,
        "src.mkv",
        fps("25"),
        vec![track(
            "V1",
            TrackKind::Video,
            vec![
                {
                    let mut c = clip("c1", "a", 12, 60, 0);
                    c.speed = 0.5;
                    c
                },
                clip("c2", "a", 60, 100, 96),
            ],
        )],
    );
    let plan = Plan::compile(&film).expect("a valid film");
    let json = serde_json::to_string_pretty(&plan).expect("a plan is serialisable");
    assert!(
        json.contains("\"num\": 524288"),
        "0.5 as an exact rational: {json}"
    );
    assert!(json.contains("24000/1001"), "the frame rate stays readable");
    let back: Plan = serde_json::from_str(&json).expect("a plan is deserialisable");
    assert_eq!(back, plan);
}

#[test]
fn a_dissolve_compiles_and_a_wipe_is_still_refused() {
    // Phase 2 rendered hard cuts only and refused a dissolve, because a transition
    // silently degraded to a cut is the defect this project exists to stop. Phase 3
    // implements dissolve, so the refusal moves to the transitions that are still
    // unimplemented — and only to those.
    //
    // The overlap is what makes it legitimate: a 12-frame dissolve means clip `c1`
    // and `c2` share 12 frames, so `c2` starts at 12 rather than 24. 24 + 12 = 36
    // frames, not 48 (SPEC C8).
    let mut c2: Clip = clip("c2", "a", 24, 48, 12);
    c2.transition_in = Some(Transition::Dissolve { frames: Frame(12) });
    let film = film_one_asset(
        "dissolve",
        fps24(),
        64,
        64,
        "src.mkv",
        fps24(),
        vec![track(
            "V1",
            TrackKind::Video,
            vec![clip("c1", "a", 0, 24, 0), c2],
        )],
    );
    let plan = Plan::compile(&film).expect("a dissolve with the overlap to match it");
    assert_eq!(
        plan.total_frames(),
        Frame(36),
        "24 + 24 - 12: the transition consumes its overlap once"
    );
    let joins = plan.joins();
    assert_eq!(joins.len(), 1);
    assert_eq!(joins[0].kind, film_exec::JoinKind::Dissolve);
    assert_eq!(joins[0].at, Frame(12));
    assert_eq!(joins[0].frames, Frame(12));

    // And the one the SPEC keeps naming: `wipe` is in the schema so an agent can
    // propose it, and is refused rather than rendered as a cut.
    let mut c2: Clip = clip("c2", "a", 24, 48, 12);
    c2.transition_in = Some(Transition::Wipe { frames: Frame(12) });
    let film = film_one_asset(
        "wipe",
        fps24(),
        64,
        64,
        "src.mkv",
        fps24(),
        vec![track(
            "V1",
            TrackKind::Video,
            vec![clip("c1", "a", 0, 24, 0), c2],
        )],
    );
    let error = match Plan::compile(&film) {
        Ok(_) => panic!("a wipe must not silently become a hard cut"),
        Err(e) => e,
    };
    assert!(
        matches!(error, ExecError::InvalidJoin { .. }),
        "E019 is reported by the validator and its text is passed through: {error:?}"
    );
    let text = error.to_string();
    assert!(text.contains("E019"), "{text}");
}

/// A clip filter is **resolved**, not dropped — and a filter that is still
/// unimplemented is still an error.
///
/// The invariant is the same one this test always carried: the IR asks for
/// something, and the compositor must either do it or say it cannot. What changed
/// is which side of the line the picture filters are on. They used to be refused
/// here, and the refusal was the only thing standing between `Motion.x` and a
/// silent no-op: a filter that is *accepted* and then never read looks exactly
/// like a filter that works. So the test now follows the filter all the way into
/// the plan, and keeps the refusal for the one filter family that is genuinely
/// not implemented yet.
#[test]
fn a_clip_filter_is_resolved_into_the_plan_rather_than_dropped() {
    let mut c = clip("c1", "a", 0, 24, 0);
    c.filters.push(film_ir::Filter::Rotate { degrees: 90.0 });
    c.filters.push(film_ir::Filter::ColorAdjust {
        brightness: Some(0.25),
        contrast: None,
        saturation: None,
        gamma: None,
    });
    let film = film_one_asset(
        "filter",
        fps24(),
        64,
        64,
        "src.mkv",
        fps24(),
        vec![track("V1", TrackKind::Video, vec![c])],
    );
    let plan = Plan::compile(&film).expect("a filter this phase implements");
    let layer = &plan.layers[0];

    let transform = layer
        .geometry
        .clone()
        .at(Frame(0), (64, 64), film_exec::Scale::FULL);
    assert_eq!(transform.rotate, 90.0, "the rotation reached the transform");
    assert!(
        !layer.geometry.is_animated(),
        "a static filter is a constant track, not a moving one"
    );
    let setting = layer.grade.clone().at(Frame(0));
    assert!(
        (setting.brightness - 0.25).abs() < 1e-6,
        "and the grade reached it"
    );
    assert_eq!(
        setting.contrast, 1.0,
        "an unset parameter is its neutral value"
    );

    // The refusal is still there for what is genuinely not implemented, and it
    // names the filter rather than the category.
    let mut audio = clip("c2", "a", 24, 48, 24);
    audio
        .filters
        .push(film_ir::Filter::Volume { gain_db: -6.0 });
    let film = film_one_asset(
        "audio-filter",
        fps24(),
        64,
        64,
        "src.mkv",
        fps24(),
        vec![track("V1", TrackKind::Video, vec![audio])],
    );
    let error = match Plan::compile(&film) {
        Ok(_) => panic!("a filter must not be silently ignored"),
        Err(e) => e,
    };
    assert!(error.to_string().contains("audio"), "{error}");
}

#[test]
fn a_caption_track_becomes_cues_rather_than_being_dropped() {
    // This test used to assert the opposite, pinning the refusal that said
    // "captions are Phase 6". It now pins the thing the refusal stood in for:
    // a caption track is not silently ignored. A cue list is a stronger
    // statement than a note, because a note can be ignored and a missing cue
    // cannot be read as present.
    let mut c = clip("cap", "a", 0, 24, 0);
    c.asset = String::new();
    c.caption = Some(film_ir::CaptionBody {
        text: "hello".into(),
        style: None,
    });
    let film = film_one_asset(
        "caption",
        fps24(),
        64,
        64,
        "src.mkv",
        fps24(),
        vec![track("T1", TrackKind::Caption, vec![c])],
    );
    let plan = Plan::compile(&film).expect("a caption track compiles into cues");
    assert_eq!(
        plan.captions.len(),
        1,
        "the track is kept: {:?}",
        plan.captions
    );
    assert_eq!(plan.captions[0].track_id, "T1");
    assert_eq!(plan.captions[0].cues.len(), 1);
    assert_eq!(plan.captions[0].cues[0].text, "hello");
    assert_eq!(plan.captions[0].cues[0].at, Frame(0));
    assert_eq!(plan.captions[0].cues[0].len, Frame(24));
    // A caption is not a picture: no layer, and the film's length is still the
    // picture's. A caption that extended the timeline would desynchronise every
    // quality gate that reads the file.
    assert!(plan.layers.is_empty(), "a caption is not a layer");
    assert!(
        plan.notes.iter().any(|n| n.contains("caption track")),
        "and the plan still says what it drew: {:?}",
        plan.notes
    );
}

#[test]
fn audio_becomes_beds_rather_than_a_note_saying_it_was_ignored() {
    // This test used to assert that the plan *reports* the audio track as
    // unmixed, which was true while the mix did not exist. It now pins the
    // stronger property: the beds are in the plan, so the mix has something to
    // sum and an agent auditing `--plan-only` can see every bed before a
    // subprocess starts.
    let film = film_one_asset(
        "audio",
        fps24(),
        64,
        64,
        "src.mkv",
        fps24(),
        vec![
            track("V1", TrackKind::Video, vec![clip("c1", "a", 0, 24, 0)]),
            track("A1", TrackKind::Audio, vec![clip("a1", "a", 0, 24, 0)]),
        ],
    );
    let plan = Plan::compile(&film).expect("an audio track is not an error");
    assert_eq!(plan.layers.len(), 1, "only the video track becomes a layer");
    assert_eq!(plan.beds.len(), 1, "the audio track becomes a bed");
    assert_eq!(plan.beds[0].clip_id, "a1");
    assert_eq!(plan.beds[0].track_id, "A1");
    assert_eq!(plan.beds[0].at, Frame(0));
    assert_eq!(plan.beds[0].len, Frame(24));
    assert!(
        !plan
            .notes
            .iter()
            .any(|n| n.contains("is not mixed") || n.contains("Phase 5")),
        "the old note is gone: {:?}",
        plan.notes
    );
    assert!(
        plan.notes.iter().any(|n| n.contains("1 audio bed(s)")),
        "and the plan says what it will mix: {:?}",
        plan.notes
    );
}

#[test]
fn a_muted_track_contributes_nothing() {
    let mut film = film_one_asset(
        "muted",
        fps24(),
        64,
        64,
        "src.mkv",
        fps24(),
        vec![
            track_ordered("V1", TrackKind::Video, 0, vec![clip("c1", "a", 0, 24, 0)]),
            track_ordered("V2", TrackKind::Video, 1, vec![clip("c2", "a", 0, 96, 0)]),
        ],
    );
    film.tracks[1].muted = true;
    let plan = Plan::compile(&film).expect("a valid film");
    assert_eq!(plan.layers.len(), 1);
    assert_eq!(
        plan.total_frames(),
        Frame(24),
        "the muted clip does not extend the film"
    );
}

#[test]
fn an_unknown_asset_is_named_in_the_error() {
    let film = film_one_asset(
        "missing",
        fps24(),
        64,
        64,
        "src.mkv",
        fps24(),
        vec![track(
            "V1",
            TrackKind::Video,
            vec![clip("c1", "nope", 0, 24, 0)],
        )],
    );
    let error = match Plan::compile(&film) {
        Ok(_) => panic!("an unknown asset must not become a zero-length clip"),
        Err(e) => e,
    };
    let text = error.to_string();
    assert!(text.contains("c1") && text.contains("nope"), "{text}");
}

#[test]
fn a_zero_or_negative_speed_is_refused() {
    for speed in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        let mut c = clip("c1", "a", 0, 24, 0);
        c.speed = speed;
        let film = film_one_asset(
            "speed",
            fps24(),
            64,
            64,
            "src.mkv",
            fps24(),
            vec![track("V1", TrackKind::Video, vec![c])],
        );
        let error = match Plan::compile(&film) {
            Ok(_) => panic!("speed {speed} must be refused"),
            Err(e) => e,
        };
        assert!(
            matches!(error, ExecError::SpeedNotPositive { .. }),
            "speed {speed} gave {error:?}"
        );
    }
}

#[test]
fn the_total_is_the_furthest_point_any_layer_reaches() {
    let film = film_one_asset(
        "total",
        fps24(),
        64,
        64,
        "src.mkv",
        fps24(),
        vec![
            track_ordered(
                "V1",
                TrackKind::Video,
                0,
                vec![clip("c1", "a", 0, 24, 0), clip("c2", "a", 24, 48, 100)],
            ),
            track_ordered("V2", TrackKind::Video, 1, vec![clip("c3", "a", 0, 48, 10)]),
        ],
    );
    let plan = Plan::compile(&film).expect("a valid film");
    // V1 ends at 124; V2 ends at 58.
    assert_eq!(plan.total_frames(), Frame(124));
    assert_eq!(plan.delivery_range(), Frame(0)..Frame(124));
}

#[test]
fn the_declared_source_colour_is_kept_in_the_plan_where_a_reader_can_see_it() {
    let film = film_one_asset(
        "colour",
        fps24(),
        64,
        64,
        "src.mkv",
        fps24(),
        vec![track(
            "V1",
            TrackKind::Video,
            vec![clip("c1", "a", 0, 24, 0)],
        )],
    );
    let plan = Plan::compile_with(
        &film,
        Some(film_exec::plan::SourceColour {
            matrix: film_exec::plan::ColourMatrix::Bt601,
            range: film_exec::plan::ColourRange::Full,
            siting: film_exec::plan::Siting::Jpeg,
        }),
        film_exec::plan::Working::GammaSrgb,
    )
    .expect("a valid film");
    let json = serde_json::to_string(&plan).expect("serialisable");
    assert!(json.contains("\"siting\":\"jpeg\""), "{json}");
    assert!(json.contains("\"working\":\"gamma_srgb\""), "{json}");
    assert_eq!(
        film_exec::plan::matrix_name(plan.layers[0].colour.matrix),
        "smpte170m"
    );
    assert_eq!(
        film_exec::plan::range_name(plan.layers[0].colour.range),
        "pc"
    );
    assert_eq!(
        film_exec::plan::chroma_siting(plan.layers[0].colour.siting).offset(),
        0.0
    );
}
