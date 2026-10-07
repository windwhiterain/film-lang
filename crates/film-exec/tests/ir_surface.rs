//! The authoring surface an agent can reach: track order, layer opacity, blend
//! mode, exposure, colour temperature, an animated grade and a transform pivot.
//!
//! The first tests in this file are the reason the rest of it can be believed.
//! Every new field has a neutral value, and "neutral" is only a claim until a
//! render of a document that names none of them is compared against the bytes it
//! produced *before* the fields existed. The three digests below were taken from
//! this branch's parent commit, not from this file, so a change to the
//! compositor's arithmetic that a neutral document cannot see still fails here.

mod support;

use std::path::{Path, PathBuf};

use film_exec::{DecodeConfig, Plan, Renderer, Scale, View, Working};
use film_ir::{Frame, TrackKind};
use support::{clip, film_one_asset, fps, make_source, scratch, track};

const RATE: &str = "24";
const CANVAS: (u32, u32) = (160, 90);
const SOURCE_FRAMES: u32 = 48;

/// Every field this branch adds to the document, as the JSON key it appears
/// under, that a document may leave out.
///
/// `order` is deliberately not here: it is always written, because it is the
/// z-order key and a track that does not state its place in the stack is the
/// document SPEC §4 says no longer counts. `authoring_surface.rs` pins that
/// asymmetry; here it would only obscure what this test is about.
const NEW_KEYS: [&str; 4] = ["opacity", "blend", "grade", "pivot"];

/// The half of the source the `first` clips show, and the half the `second`
/// clips show.
///
/// The two halves are different frames of one `testsrc2` pattern, which burns a
/// frame counter into every picture. That matters: a two-track film whose tracks
/// show the *same* frames composites to the same picture whichever one is on
/// top, so its z-order would be unobservable and any digest taken from it would
/// prove nothing.
const HALF: i64 = 24;

fn source_dir(name: &str) -> PathBuf {
    let dir = scratch(&format!("ir-surface/{name}"));
    make_source(&dir, "src.mkv", SOURCE_FRAMES, RATE, CANVAS.0, CANVAS.1);
    dir
}

fn delivery_view() -> View {
    View::scaled(CANVAS, Scale::FULL, Working::Linear)
}

/// Every 8-bit code value of every frame, as one buffer.
///
/// `rgb8()` rather than the working values: the working values are `f32` and a
/// difference in the last bit of one would be invisible here while still being a
/// difference in the bytes the encoder is handed.
fn render_digest(plan: &Plan, root: &Path) -> u64 {
    let mut renderer = Renderer::new(plan.clone(), root, delivery_view(), DecodeConfig::default());
    let mut bytes: Vec<u8> = Vec::new();
    for frame in renderer
        .frames(Frame(0)..plan.total_frames())
        .expect("a window")
        .map(|f| f.expect("a frame"))
    {
        bytes.extend_from_slice(&frame.rgb8());
    }
    support::fnv1a(&bytes)
}

/// One video track, one 24-frame clip, and nothing else at all.
fn plain(name: &str) -> film_ir::Film {
    film_one_asset(
        name,
        fps(RATE),
        CANVAS.0,
        CANVAS.1,
        "src.mkv",
        fps(RATE),
        vec![track(
            "V1",
            TrackKind::Video,
            vec![clip("c1", "a", 0, HALF, 0)],
        )],
    )
}

/// Two video tracks of different footage. `(under, over)` names which half of
/// the source each track shows **in document order**, so swapping the arguments
/// swaps the composite and the digests have to differ.
fn stacked(name: &str, under: (i64, i64), over: (i64, i64)) -> film_ir::Film {
    film_one_asset(
        name,
        fps(RATE),
        CANVAS.0,
        CANVAS.1,
        "src.mkv",
        fps(RATE),
        vec![
            track(
                "V1",
                TrackKind::Video,
                vec![clip("under", "a", under.0, under.1, 0)],
            ),
            track(
                "V2",
                TrackKind::Video,
                vec![clip("over", "a", over.0, over.1, 0)],
            ),
        ],
    )
}

fn compile(film: &film_ir::Film) -> Plan {
    Plan::compile(film).expect("a valid film")
}

/// FNV-1a of every rendered frame, taken from the parent commit — the only build
/// that can answer "what did the old binary do".
///
/// * `PLAIN`: one video track, one clip. Names no new field at all.
/// * `STACKED`: two video tracks, the second half of the source over the first.
/// * `REVERSED`: the same two tracks with the other track written first.
const PLAIN: u64 = 14_453_283_545_999_825_793;
const STACKED: u64 = 689_537_135_584_786_498;
const REVERSED: u64 = 14_453_283_545_999_825_793;

#[test]
fn the_digests_are_measured_not_guessed() {
    for (name, digest) in [
        ("PLAIN", PLAIN),
        ("STACKED", STACKED),
        ("REVERSED", REVERSED),
    ] {
        assert_ne!(digest, 0, "{name} is a placeholder, so it measures nothing");
    }
    assert_ne!(
        STACKED, REVERSED,
        "if the two orders produced the same pixels, no test below them would mean anything"
    );
    assert_ne!(
        PLAIN, STACKED,
        "a stacked film must not look like a single-track one, or the stack is not being drawn"
    );
}

#[test]
fn a_document_naming_none_of_the_new_fields_renders_the_previous_bytes() {
    let Some(_) = support::require_ffmpeg() else {
        return;
    };
    let root = source_dir("plain");
    let film = plain("plain");
    let json = film.to_json().expect("a document");
    for key in NEW_KEYS {
        assert!(
            !json.contains(&format!("\"{key}\"")),
            "this film is supposed to name none of the new fields, and it names `{key}`:\n{json}"
        );
    }
    assert_eq!(render_digest(&compile(&film), &root), PLAIN);
}

#[test]
fn two_tracks_in_written_order_still_paint_in_written_order() {
    let Some(_) = support::require_ffmpeg() else {
        return;
    };
    let root = source_dir("stacked");
    let film = stacked("stacked", (0, HALF), (HALF, SOURCE_FRAMES as i64));
    assert_eq!(render_digest(&compile(&film), &root), STACKED);
}

#[test]
fn swapping_the_two_tracks_in_the_document_swaps_the_composite() {
    let Some(_) = support::require_ffmpeg() else {
        return;
    };
    let root = source_dir("reversed");
    let film = stacked("reversed", (HALF, SOURCE_FRAMES as i64), (0, HALF));
    assert_eq!(render_digest(&compile(&film), &root), REVERSED);
}

#[test]
fn the_stack_is_not_ordered_by_its_track_ids() {
    // A film whose first track is `V9` and whose second is `V1`, showing the
    // halves in the order that composites to `REVERSED`. If the compositor read
    // the z-order out of anything but the declared order — the track id, the
    // kind, the number of clips — this would land on `STACKED` instead.
    let Some(_) = support::require_ffmpeg() else {
        return;
    };
    let root = source_dir("ids");
    let mut film = stacked("ids", (HALF, SOURCE_FRAMES as i64), (0, HALF));
    film.tracks[0].id = "V9".into();
    film.tracks[1].id = "V1".into();
    let plan = compile(&film);
    let ids: Vec<&str> = plan.layers.iter().map(|l| l.clip_id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["under", "over"],
        "the track written first paints first, whatever it is called"
    );
    assert_eq!(render_digest(&plan, &root), REVERSED);
}
