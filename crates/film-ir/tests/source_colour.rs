//! A source's colour is a statement the document makes, not a value the
//! compositor supplies.
//!
//! The defect this file closes is SPEC §8's: while `SourceColour` lived in
//! `film-exec` as a parameter of `Plan::compile_with`, every asset in a film
//! was read as one belief, the plan report admitted it in a single `note`, and
//! a document mixing an SD source with an HD one could not be expressed at all.
//!
//! Three things have to hold, and they are separate claims:
//!
//! 1. **A colour round-trips through JSON.** It is a field in the document, so
//!    it is written and read like every other one.
//! 2. **Absence is not a value.** An asset that says nothing is `None`, which
//!    is not the same as "BT.709 limited": the compositor falls back, but the
//!    plan keeps the two apart so the fallback is reportable. A field that
//!    defaulted silently would make the belief invisible, which is the failure
//!    the field exists to prevent.
//! 3. **A partial statement is not a statement.** Half a colour — a matrix with
//!    no range — is refused by the probe rather than completed from defaults.

mod support;

use film_ir::{ColourMatrix, ColourRange, Siting, SourceColour};
use support::{FPS, asset, asset_with_colour, base_film, enum_values, schema};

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

/// The colour survives a round-trip, in the spelling the document uses.
///
/// `bt601` rather than `smpte170m` and `limited` rather than `tv`: the IR names
/// things in its own vocabulary and the conversion to ffmpeg's is the
/// compositor's job. A round-trip that changed the spelling would mean the
/// decoder was being handed something the document never said.
#[test]
fn a_declared_colour_survives_the_json_round_trip() {
    let mut film = base_film();
    film.assets[0] = asset_with_colour("a", sd());

    let json = serde_json::to_string(&film).expect("serialisable");
    assert!(json.contains("\"bt601\""), "{json}");
    assert!(json.contains("\"limited\""), "{json}");
    assert!(json.contains("\"mpeg2\""), "{json}");

    let back: film_ir::Film = serde_json::from_str(&json).expect("parseable");
    assert_eq!(back.assets[0].media.colour, Some(sd()));
}

/// An asset that says nothing is absent, and absence is what the JSON carries.
///
/// **This is the whole point of `Option`.** A `SourceColour` field with a serde
/// default would serialise an asset that declared nothing as `bt709`, and the
/// next reader — a probe, a validator, a second agent — could not tell a
/// declaration from a default. So the key is simply not written.
#[test]
fn an_asset_that_declares_no_colour_writes_no_colour_key() {
    let film = base_film();
    assert_eq!(film.assets[0].media.colour, None);

    let json = serde_json::to_string(&film).expect("serialisable");
    assert!(
        !json.contains("\"colour\""),
        "an undeclared colour must not appear as a value: {json}"
    );

    let back: film_ir::Film = serde_json::from_str(&json).expect("parseable");
    assert_eq!(
        back.assets[0].media.colour, None,
        "and it must read back as absent, not as a default"
    );
}

/// A document can say two different things about two sources at once.
///
/// This is the claim the type could not express while it lived in
/// `compile_with`: one parameter, one belief, so a cut between an SD insert and
/// an HD master was unrepresentable rather than merely wrong.
#[test]
fn one_document_may_declare_two_different_source_colours() {
    let mut film = base_film();
    film.assets[0] = asset_with_colour("a", sd());
    film.assets.push(asset_with_colour("b", full_hd()));

    let json = serde_json::to_string(&film).expect("serialisable");
    assert!(json.contains("\"bt601\""), "{json}");
    assert!(json.contains("\"bt709\""), "{json}");

    let back: film_ir::Film = serde_json::from_str(&json).expect("parseable");
    assert_eq!(back.assets[0].media.colour, Some(sd()));
    assert_eq!(back.assets[1].media.colour, Some(full_hd()));
}

/// The `properties` of a `MediaInfo`, reached the way the schema nests it.
///
/// Assets are inlined rather than `$def`-referenced, so the path is walked from
/// the root. Written as a walk rather than a hard-coded string so it cannot rot
/// silently if the schema's nesting changes.
fn media_properties() -> serde_json::Value {
    schema()["properties"]["assets"]["items"]["properties"]["media"]["properties"].clone()
}

/// The schema knows about the field, whether or not anyone remembered.
///
/// The other tests in this crate derive their expectations from the generated
/// schema rather than writing the field list down, because a list typed beside
/// a type is a list that can fall behind it. This one is the direct check: a
/// field added without a test then fails here instead of escaping.
#[test]
fn the_generated_schema_carries_the_colour_field() {
    let media = media_properties();
    assert!(
        media.get("colour").is_some(),
        "MediaInfo has no colour in the schema: {media}"
    );
}

/// The enum names are the IR's own, and they are closed.
///
/// Three, not five: `primaries` and `transfer` are **not** carried, and that is
/// a decision rather than an omission. The compositor converts YUV to linear
/// working light and back, and what it needs is the matrix, the range and the
/// siting — a source's primaries and transfer curve are properties of an
/// *appearance* transform this compositor does not perform. Carrying them would
/// imply it honours them, which it does not.
///
/// The wire spelling is `snake_case`, so `Bt601` is what an agent writes and
/// what the round-trip above asserts.
#[test]
fn the_colour_enums_are_closed_at_exactly_the_three_the_compositor_honours() {
    let media = media_properties();
    let colour = &media["colour"];
    let matrix = enum_values(&colour["properties"]["matrix"]);
    assert_eq!(matrix, vec!["bt601", "bt709", "smpte240"]);
    assert_eq!(
        enum_values(&colour["properties"]["range"]),
        vec!["limited", "full"]
    );
    assert_eq!(
        enum_values(&colour["properties"]["siting"]),
        vec!["mpeg2", "jpeg"]
    );

    // And nothing else is claimed. `primaries` and `transfer` would be fields
    // the compositor cannot honour, so their absence is the design.
    let keys: Vec<String> = media
        .as_object()
        .expect("an object")
        .keys()
        .cloned()
        .collect();
    for absent in ["primaries", "transfer", "colour_space"] {
        assert!(
            !keys.iter().any(|k| k == absent),
            "the compositor does not honour {absent}, so the IR must not claim it"
        );
    }
}

/// The document's fixture carries no colour, so every IR test above is testing
/// the absent case unless it says otherwise.
///
/// Written down rather than assumed: `asset()` is shared by this crate's other
/// test files, so a change that started declaring a colour in the fixture would
/// silently move what those tests exercise.
#[test]
fn the_shared_fixture_declares_nothing() {
    assert_eq!(asset("x", 1.0).media.colour, None);
    assert_eq!(FPS.num, 24);
}
