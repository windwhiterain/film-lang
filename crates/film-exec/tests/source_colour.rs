//! What a source is read as, and how you can tell whether anyone said.
//!
//! SPEC §8 listed this as a defect: while `SourceColour` lived in `film-exec` as
//! a parameter of `Plan::compile_with`, every asset in a film was read as one
//! belief, and the plan's own note admitted it in a single line that no test
//! could hold still.
//!
//! These are the claims that replaced it. Each is about a *different* failure,
//! so each is a separate test:
//!
//! 1. a declared colour reaches the layer, per asset;
//! 2. an undeclared one is **named** in the notes rather than silently believed;
//! 3. the two are not interchangeable — an assumption is marked as one;
//! 4. BT.240 is a real matrix, so a document can say it and mean it.

mod support;

use film_exec::Plan;
use film_exec::colour::{Range as CodeRange, Rgb, YuvMatrix};
use film_exec::plan::{
    chroma_siting, code_range, describe_colour, matrix_name, range_name, yuv_matrix,
};
use film_ir::{ColourMatrix, ColourRange, Film, Fps, Siting, SourceColour, TrackKind};
use support::{clip, film_one_asset, film_with_coloured_asset, track};

fn fps24() -> Fps {
    Fps { num: 24, den: 1 }
}

fn sd() -> SourceColour {
    SourceColour {
        matrix: ColourMatrix::Bt601,
        range: ColourRange::Limited,
        siting: Siting::Mpeg2,
    }
}

fn full_hd() -> SourceColour {
    SourceColour {
        matrix: ColourMatrix::Bt709,
        range: ColourRange::Full,
        siting: Siting::Jpeg,
    }
}

/// Two clips, each off a differently-coloured asset.
///
/// The film is built by hand because the fixture only ever makes one asset, and
/// the whole claim is about a plan holding **two** answers at once.
fn mixed_film() -> Film {
    let mut film = film_one_asset(
        "t",
        fps24(),
        160,
        90,
        "sd.mkv",
        fps24(),
        vec![track(
            "V1",
            TrackKind::Video,
            vec![clip("c1", "a", 0, 24, 0), clip("c2", "b", 24, 48, 24)],
        )],
    );
    film_with_coloured_asset(&mut film, "b", full_hd());
    film.assets[0].media.colour = Some(sd());
    film
}

/// Each layer is read as the colour **its own** asset declared.
///
/// This is the claim the old API could not make at all: one parameter, one
/// belief, so a cut between an SD insert and an HD master was not merely
/// mis-decoded — it was unrepresentable.
#[test]
fn each_layer_is_read_as_the_colour_its_own_asset_declared() {
    let plan = Plan::compile(&mixed_film()).expect("a valid film");
    assert_eq!(plan.layers.len(), 2);
    assert_eq!(plan.layers[0].asset_id, "a");
    assert_eq!(plan.layers[0].colour, sd());
    assert_eq!(plan.layers[1].asset_id, "b");
    assert_eq!(plan.layers[1].colour, full_hd());
    assert_ne!(
        plan.layers[0].colour, plan.layers[1].colour,
        "the two layers must not share one belief"
    );
}

/// An asset that declared nothing is **named**, by id, in the plan's notes.
///
/// A decode has to believe something, so the fallback is unavoidable — refusing
/// would make every document written before this field unrenderable. The claim
/// is that the belief is *visible*: an agent reading `--plan-only` can find out
/// which sources are being guessed.
#[test]
fn an_asset_that_declares_nothing_is_named_in_the_notes() {
    let film = film_one_asset(
        "t",
        fps24(),
        160,
        90,
        "unknown.mkv",
        fps24(),
        vec![track(
            "V1",
            TrackKind::Video,
            vec![clip("c1", "a", 0, 24, 0)],
        )],
    );
    assert_eq!(
        film.assets[0].media.colour, None,
        "the fixture declares nothing"
    );

    let plan = Plan::compile(&film).expect("a valid film");
    let note = plan
        .notes
        .iter()
        .find(|n| n.contains("declares no colour"))
        .unwrap_or_else(|| panic!("no colour note in {:?}", plan.notes));
    assert!(note.contains("`a`"), "the note must name the asset: {note}");
    assert!(
        note.contains("bt709"),
        "and must say what it was read as, not merely that it guessed: {note}"
    );
}

/// The fallback and the declaration are different claims, and the plan says
/// which one it is.
///
/// `colour_is_declared` exists for one reason: a plan that publishes a colour
/// has to be able to publish its provenance too. A full-range source read as
/// limited loses contrast in the shadows **without raising an error**, so the
/// only place the mistake can be caught is before delivery.
#[test]
fn a_believed_colour_is_not_reported_as_a_declared_one() {
    let undeclared = film_one_asset(
        "t",
        fps24(),
        160,
        90,
        "u.mkv",
        fps24(),
        vec![track(
            "V1",
            TrackKind::Video,
            vec![clip("c1", "a", 0, 24, 0)],
        )],
    );
    let plan = Plan::compile(&undeclared).expect("a valid film");
    assert_eq!(plan.layers[0].colour, SourceColour::DEFAULT);
    assert!(
        !plan.layers[0].colour_is_declared,
        "a colour nobody stated must not be published as though it were"
    );

    let declared = Plan::compile(&mixed_film()).expect("a valid film");
    assert!(declared.layers[0].colour_is_declared);
    assert!(declared.layers[1].colour_is_declared);
    assert!(
        !declared
            .notes
            .iter()
            .any(|n| n.contains("declares no colour")),
        "a fully declared film must carry no fallback note: {:?}",
        declared.notes
    );
}

/// One asset, forty clips: one note, not forty.
///
/// The reason the note loop runs over assets rather than clips. A belief printed
/// once per clip is noise, and noise is what made the old single note
/// unauditable.
#[test]
fn one_undeclared_asset_is_noted_once_however_many_clips_use_it() {
    let film = film_one_asset(
        "t",
        fps24(),
        160,
        90,
        "u.mkv",
        fps24(),
        vec![track(
            "V1",
            TrackKind::Video,
            vec![
                clip("c1", "a", 0, 24, 0),
                clip("c2", "a", 24, 48, 24),
                clip("c3", "a", 48, 72, 48),
            ],
        )],
    );
    let plan = Plan::compile(&film).expect("a valid film");
    assert_eq!(plan.layers.len(), 3);
    let count = plan
        .notes
        .iter()
        .filter(|n| n.contains("declares no colour"))
        .count();
    assert_eq!(count, 1, "one asset is one belief: {:?}", plan.notes);
}

/// The override still overrides, and it counts as a statement rather than a
/// guess.
///
/// `compile_with` is how a preview or a test names a colour without building a
/// document to say it. The flag is about **who chose this colour**, not about
/// whether it arrived as JSON — so an override is `true`, exactly like a
/// declaration, because both are a deliberate choice and only the compositor's
/// fallback is not.
#[test]
fn an_explicit_override_beats_the_document_and_is_not_a_guess() {
    let film = mixed_film();
    let plan = Plan::compile_with(
        &film,
        Some(SourceColour {
            matrix: ColourMatrix::Smpte240,
            range: ColourRange::Full,
            siting: Siting::Mpeg2,
        }),
        film_exec::plan::Working::Linear,
    )
    .expect("a valid film");
    for layer in &plan.layers {
        assert_eq!(layer.colour.matrix, ColourMatrix::Smpte240);
        assert!(
            layer.colour_is_declared,
            "an override is someone naming a colour on purpose, not a fallback"
        );
    }
}

/// BT.240 is a real matrix, not BT.709 under another name.
///
/// The IR can say `smpte240`, and the tempting shortcut is to decode it as
/// BT.709 — a real BT.240 source would then come out the wrong colour while the
/// plan reported the matrix the document asked for.
#[test]
fn smpte240_is_not_decoded_as_bt709() {
    assert_ne!(
        yuv_matrix(ColourMatrix::Smpte240),
        yuv_matrix(ColourMatrix::Bt709),
        "BT.240 mapped onto BT.709 would silently misdecode a real BT.240 source"
    );
}

/// Every matrix round-trips a saturated red, so none of them invents one.
///
/// A wrong matrix is invisible on grey — the three agree there by construction —
/// which is why saturated colour is the only probe worth running.
#[test]
fn every_matrix_round_trips_a_saturated_red() {
    let red = Rgb {
        r: 1.0,
        g: 0.0,
        b: 0.0,
    };
    for matrix in [YuvMatrix::Bt601, YuvMatrix::Bt709, YuvMatrix::Bt240] {
        let back = matrix.yuv_to_rgb(matrix.rgb_to_yuv(red));
        assert!(
            (back.r - 1.0).abs() < 1e-3 && back.g.abs() < 1e-3 && back.b.abs() < 1e-3,
            "{matrix:?} did not round-trip red: {back:?}"
        );
    }
}

/// The three really are three matrices rather than three names for one.
#[test]
fn the_three_matrices_are_distinguishable() {
    let probe = Rgb {
        r: 1.0,
        g: 0.5,
        b: 0.25,
    };
    let luma = |m: YuvMatrix| m.rgb_to_yuv(probe).y;
    assert!((luma(YuvMatrix::Bt601) - luma(YuvMatrix::Bt709)).abs() > 1e-3);
    assert!((luma(YuvMatrix::Bt709) - luma(YuvMatrix::Bt240)).abs() > 1e-3);
}

/// The ffmpeg spellings are what ffmpeg accepts, and BT.240 is the one
/// substitution the plan has to disclose.
///
/// `in_color_matrix` rejects the bare name `smpte240m` on some builds, so BT.240
/// is asked for as `fcc`. That is a substitution, and the only defence is that
/// the report prints the **declared** name rather than this one.
#[test]
fn the_ffmpeg_spellings_are_the_ones_ffmpeg_accepts() {
    assert_eq!(matrix_name(ColourMatrix::Bt601), "smpte170m");
    assert_eq!(matrix_name(ColourMatrix::Bt709), "bt709");
    assert_eq!(matrix_name(ColourMatrix::Smpte240), "fcc");
    assert_eq!(range_name(ColourRange::Limited), "tv");
    assert_eq!(range_name(ColourRange::Full), "pc");

    // And the report says `smpte240`, not `fcc`, so the substitution is visible.
    assert!(
        describe_colour(&SourceColour {
            matrix: ColourMatrix::Smpte240,
            range: ColourRange::Limited,
            siting: Siting::Mpeg2,
        })
        .contains("smpte240"),
        "the report must name what the document said, not what ffmpeg was handed"
    );
}

/// Each IR enum maps onto the arithmetic's own type, and none is dropped.
#[test]
fn every_declared_attribute_reaches_the_arithmetic() {
    assert_eq!(yuv_matrix(ColourMatrix::Bt601), YuvMatrix::Bt601);
    assert_eq!(yuv_matrix(ColourMatrix::Bt709), YuvMatrix::Bt709);
    assert_eq!(yuv_matrix(ColourMatrix::Smpte240), YuvMatrix::Bt240);
    assert_eq!(chroma_siting(Siting::Mpeg2).offset(), 0.5);
    assert_eq!(chroma_siting(Siting::Jpeg).offset(), 0.0);
    assert_eq!(code_range(ColourRange::Limited), CodeRange::Limited);
    assert_eq!(code_range(ColourRange::Full), CodeRange::Full);
}
