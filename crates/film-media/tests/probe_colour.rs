//! ffprobe's spelling of a colour, and what counts as having said it at all.
//!
//! The rule under test is the strict one: a source declares its colour **fully
//! or not at all**. Half a statement is not half a colour — it is a container
//! that someone filled in one field of, and completing it from defaults is the
//! compositor guessing, which is the thing this whole change exists to stop.
//!
//! Hand-built JSON rather than a real file: `colour_of` is a pure function over
//! one entry of ffprobe's `streams` array, and a fixture that needs a subprocess
//! to vary its input cannot test a dozen combinations of present-and-absent
//! fields.

use film_ir::{ColourMatrix, ColourRange, Siting, SourceColour};
use film_media::colour_of;
use serde_json::{Value, json};

fn stream(colour: serde_json::Value) -> serde_json::Value {
    colour
}

fn full(matrix: &str, range: &str, location: &str) -> serde_json::Value {
    stream(json!({
        "color_space": matrix,
        "color_range": range,
        "chroma_location": location,
    }))
}

/// The ordinary case: everything present, mapped into the IR's vocabulary.
#[test]
fn a_fully_described_stream_maps_into_the_ir_vocabulary() {
    assert_eq!(
        colour_of(&full("bt709", "tv", "centre")),
        Some(SourceColour {
            matrix: ColourMatrix::Bt709,
            range: ColourRange::Limited,
            siting: Siting::Mpeg2,
        })
    );
    assert_eq!(
        colour_of(&full("smpte170m", "pc", "left")),
        Some(SourceColour {
            matrix: ColourMatrix::Bt601,
            range: ColourRange::Full,
            siting: Siting::Jpeg,
        })
    );
}

/// BT.240 arrives under two names, and both mean the same thing to us.
///
/// ffmpeg writes `smpte240m` for the matrix and `fcc` for the closely related
/// container-level tag; both carry Kr 0.240 / Kb 0.110, which is the number the
/// compositor's arithmetic actually uses.
#[test]
fn both_spellings_of_bt240_are_read_as_bt240() {
    let expected = Some(SourceColour {
        matrix: ColourMatrix::Smpte240,
        range: ColourRange::Limited,
        siting: Siting::Mpeg2,
    });
    assert_eq!(colour_of(&full("smpte240m", "tv", "centre")), expected);
    assert_eq!(colour_of(&full("fcc", "tv", "centre")), expected);
}

/// BT.601 has three spellings, because containers disagree about it.
///
/// `smpte170m` is the standard one; `bt470bg` is what a PAL file often says;
/// and `smpte170b` is the variant with the 7.5 kHz setup pedestal, which shares
/// the Kr/Kb the compositor uses. All three reach the same matrix, and refusing
/// two of them would mean most SD material arrives undeclared — which is the
/// fallback this whole change is trying to make rarer.
#[test]
fn every_spelling_of_bt601_is_read_as_bt601() {
    for spelling in ["smpte170m", "bt470bg", "smpte170b"] {
        assert_eq!(
            colour_of(&full(spelling, "tv", "centre")).map(|c| c.matrix),
            Some(ColourMatrix::Bt601),
            "{spelling} should read as BT.601"
        );
    }
}

/// **A partial statement is not a statement.**
///
/// Each of these is missing one field, and each must read as `None` — not as a
/// colour with the other two filled in. A stream carrying only `color_space`
/// has told us its matrix; it has not told us its range, and defaulting that to
/// studio swing is precisely the silent misdecode that costs shadow contrast.
#[test]
fn a_partially_described_stream_declares_nothing() {
    let partial = [
        json!({ "color_space": "bt709" }),
        json!({ "color_space": "bt709", "color_range": "tv" }),
        json!({ "color_range": "tv", "chroma_location": "centre" }),
        json!({ "color_space": "bt709", "chroma_location": "left" }),
        json!({}),
    ];
    for fields in partial {
        assert_eq!(
            colour_of(&stream(fields.clone())),
            None,
            "an incomplete stream must not be completed from defaults: {fields}"
        );
    }
}

/// A name the probe does not recognise is silence, not a guess.
///
/// An unrecognised `color_space` means this build of ffprobe is reporting
/// something newer than the IR models. Reading it as BT.709 would be the
/// compositor deciding on the author's behalf, so it reads as nothing.
#[test]
fn an_unrecognised_name_declares_nothing() {
    for (space, range, location) in [
        ("bt2020nc", "tv", "centre"),
        ("unknown", "tv", "centre"),
        ("bt709", "something", "centre"),
        ("bt709", "tv", "somewhere"),
    ] {
        assert_eq!(
            colour_of(&full(space, range, location)),
            None,
            "{space}/{range}/{location} is not something the IR models"
        );
    }
}

/// A non-string value is silence too.
///
/// ffprobe writes `null` for an absent attribute on some builds and omits the
/// key on others. Both mean the same thing and neither is a value.
#[test]
fn a_null_attribute_is_not_a_value() {
    assert_eq!(
        colour_of(&stream(json!({
            "color_space": Value::Null,
            "color_range": Value::Null,
            "chroma_location": Value::Null,
        }))),
        None
    );
}

/// BT.2020 is deliberately not modelled, and that is a decision worth pinning.
///
/// It is the matrix the project will need first when it grows past HD, and it is
/// **not** here yet. The test exists so that when somebody adds it, this fails
/// and they have to answer whether the compositor can actually decode it — rather
/// than the variant appearing because a file mentioned it.
#[test]
fn bt2020_is_not_modelled_yet_and_that_is_deliberate() {
    assert_eq!(
        colour_of(&full("bt2020nc", "tv", "centre")),
        None,
        "BT.2020 is out of scope; adding it needs the matrix, not the name"
    );
}
