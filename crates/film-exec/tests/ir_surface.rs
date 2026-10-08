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
use support::{clip, film_one_asset, fps, make_source, scratch, track, track_ordered};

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
/// the source each track shows, and each is written to the order that puts it
/// there: `under` is the lower `order`, `over` the higher.
///
/// Both tracks are written in that same order here so that the helper says only
/// one thing. [`the_stack_follows_the_declared_order_and_not_the_written_order`]
/// is the test that writes them the other way round.
fn stacked(name: &str, under: (i64, i64), over: (i64, i64)) -> film_ir::Film {
    film_one_asset(
        name,
        fps(RATE),
        CANVAS.0,
        CANVAS.1,
        "src.mkv",
        fps(RATE),
        vec![
            track_ordered(
                "V1",
                TrackKind::Video,
                0,
                vec![clip("under", "a", under.0, under.1, 0)],
            ),
            track_ordered(
                "V2",
                TrackKind::Video,
                1,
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
/// * `REVERSED`: the same two tracks showing the halves the other way up.
///
/// The last two are the important pair, and they are what the `order` work has to
/// earn. They were measured on a build where the stack came from **document
/// position**, so every fixture below now has to reach the same two numbers by a
/// different route: a declared `order` instead of a place in the file. The bytes
/// are therefore unchanged while the *reason* they are those bytes is not, which
/// is the whole claim — a neutral document still renders exactly as it did.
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
fn two_tracks_at_0_and_1_paint_in_that_order() {
    let Some(_) = support::require_ffmpeg() else {
        return;
    };
    let root = source_dir("stacked");
    let film = stacked("stacked", (0, HALF), (HALF, SOURCE_FRAMES as i64));
    assert_eq!(render_digest(&compile(&film), &root), STACKED);
}

#[test]
fn the_stack_follows_the_declared_order_and_not_the_written_order() {
    // The two tracks of `STACKED`, written the other way round in the file and
    // carrying the same two `order`s. If the compositor read its z-order out of
    // document position, this would land on `REVERSED` instead; if it read the
    // declared order, it lands on the same bytes as before.
    //
    // This is the test that `order` exists for, and it is also the one that
    // *reverses* the claim the old version of this file made. Document order used
    // to be the rule, so swapping the tracks swapped the picture; that was
    // convenient for a hand-written film and meaningless for a generated one,
    // where a diff that reorders two tracks should not change the render.
    let Some(_) = support::require_ffmpeg() else {
        return;
    };
    let root = source_dir("declared");
    let mut film = stacked("declared", (0, HALF), (HALF, SOURCE_FRAMES as i64));
    film.tracks.reverse();
    assert_eq!(
        film.tracks[0].id, "V2",
        "the track written first now carries the higher order"
    );
    assert_eq!(render_digest(&compile(&film), &root), STACKED);
}

#[test]
fn two_video_tracks_claiming_one_order_are_refused() {
    // A z-order both tracks claim is a document that does not say what it means.
    // The plan refuses it rather than tie-breaking on document order, which is
    // the rule this field exists to replace - silently falling back to it would
    // make `order` a suggestion.
    let mut film = stacked("tied", (0, HALF), (HALF, SOURCE_FRAMES as i64));
    film.tracks[1].order = film.tracks[0].order;
    let err = support::expect_error(Plan::compile(&film));
    assert!(
        matches!(err, film_exec::ExecError::SharedTrackOrder { .. }),
        "a tied stack is refused, not rendered: {err:?}"
    );
    let text = err.to_string();
    assert!(
        text.contains("E034"),
        "the validator's own code is named: {text}"
    );
    assert!(
        text.contains("V1") && text.contains("V2"),
        "both tracks are: {text}"
    );
    assert!(
        !text.contains("suggest"),
        "there is nothing to suggest: any other number would be a guess about which \
         track the author meant on top"
    );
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
        "the lower order paints first, whatever it is called"
    );
    assert_eq!(render_digest(&plan, &root), REVERSED);
}
