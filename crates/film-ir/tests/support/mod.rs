#![allow(dead_code)]
//! Fixtures shared by the integration tests, and the schema walker they derive
//! their expectations from.
//!
//! Not a test binary itself: `tests/support/mod.rs` is never compiled as one.
//!
//! # Why the schema is the source of truth here
//!
//! Two tests in this crate need to know *what fields a type has* and neither may
//! write that down. `Motion::curves()` decides which animated properties the
//! validator visits, and `Grade::knobs()` decides which grading parameters it
//! visits, so a list typed next to either one is a list that can fall behind the
//! type — and the failure is silent. A curve the list forgot is never checked,
//! and no issue can name a field that is not in the list.
//!
//! The generated JSON Schema is a *second, independent* witness: `schemars`
//! builds it from the serde attributes and the struct definition, so it knows
//! about a new field whether or not anyone remembered. The tests here read the
//! schema, derive the expected set, and compare the two. A field added without
//! being listed then fails a test instead of escaping validation.

use film_ir::{
    Asset, Clip, Film, Fps, Frame, MediaInfo, MediaKind, Rights, SourceColour, Track, TrackKind,
};
use serde_json::Value;

pub const FPS: Fps = Fps { num: 24, den: 1 };

pub fn asset(id: &str, seconds: f64) -> Asset {
    Asset {
        id: id.into(),
        path: format!("{id}.mkv"),
        media: MediaInfo {
            duration: seconds,
            kind: MediaKind::Video,
            width: Some(160),
            height: Some(90),
            fps: FPS,
            video_codec: Some("ffv1".into()),
            pix_fmt: Some("yuv420p".into()),
            has_audio: Some(false),
            audio_codec: None,
            audio_channels: None,
            sample_rate: None,
            size_bytes: None,
            colour: None,
        },
        rights: Some(Rights::default()),
        shots: Vec::new(),
        frames: None,
    }
}

/// An asset whose colour the document does declare.
pub fn asset_with_colour(id: &str, colour: SourceColour) -> Asset {
    let mut a = asset(id, 60.0);
    a.media.colour = Some(colour);
    a
}

/// A clip with nothing but a source range and a position.
pub fn clip(id: &str) -> Clip {
    Clip {
        id: id.into(),
        asset: "a".into(),
        src_in: Frame(0),
        src_out: Frame(48),
        at: Frame(0),
        speed: 1.0,
        speed_curve: None,
        opacity: 1.0,
        blend: film_ir::BlendMode::Normal,
        grade: None,
        pivot: None,
        transition_in: None,
        filters: Vec::new(),
        caption: None,
        intent: Some("the only clip in the film".into()),
        evidence: None,
    }
}

/// One asset, one video track, one clip: the smallest film the validator accepts.
pub fn base_film() -> Film {
    let mut f = Film::new("t", FPS, 160, 90);
    f.assets.push(asset("a", 60.0));
    f.tracks.push(Track {
        id: "V1".into(),
        kind: TrackKind::Video,
        order: 0,
        muted: false,
        clips: vec![clip("c1")],
    });
    f
}

/// Every issue in a report, for a test that wants to point at one.
pub fn issues_with_code<'a>(report: &'a film_ir::Report, code: &str) -> Vec<&'a film_ir::Issue> {
    report.issues.iter().filter(|i| i.code == code).collect()
}

/// The `field` of the one issue with this code, which is the only reason the
/// code exists: an agent that is told what is wrong has to be able to find it.
pub fn field_of<'a>(report: &'a film_ir::Report, code: &str) -> &'a str {
    let found = issues_with_code(report, code);
    assert_eq!(
        found.len(),
        1,
        "expected exactly one {code}, got {}: {}",
        found.len(),
        report.render()
    );
    found[0]
        .field
        .as_deref()
        .unwrap_or_else(|| panic!("{code} must name the field it is about"))
}

// ===========================================================================
// Reading the generated schema
// ===========================================================================

/// The whole document schema, as JSON.
pub fn schema() -> Value {
    serde_json::to_value(film_ir::schema::film_schema()).expect("the schema is JSON")
}

/// The `properties` object of a clip, in the generated schema.
pub fn clip_properties() -> Value {
    schema()["properties"]["tracks"]["items"]["properties"]["clips"]["items"]["properties"].clone()
}

/// Every `enum` a schema node states, at any depth below it.
///
/// `schemars` splits a unit enum whose variants carry doc comments into a
/// `oneOf` of single-value arms, and writes a defaulted one under `allOf`, so a
/// reader that only looks for a top-level `enum` finds nothing and concludes —
/// wrongly — that the set is empty.
pub fn enum_values(node: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(values) = node.get("enum").and_then(Value::as_array) {
        out.extend(values.iter().filter_map(|v| v.as_str().map(str::to_string)));
    }
    for key in ["allOf", "oneOf", "anyOf"] {
        if let Some(arms) = node.get(key).and_then(Value::as_array) {
            for arm in arms {
                out.extend(enum_values(arm));
            }
        }
    }
    out
}

/// Is this schema node a [`film_ir::Curve`]?
///
/// Recognised by shape, not by name: a curve is an object whose properties
/// include `keys` and `timebase`, which is what a `Curve` is in every place it
/// appears. Naming the check after the type would make it a list again.
pub fn is_curve(node: &Value) -> bool {
    let Some(props) = node.get("properties").and_then(Value::as_object) else {
        return false;
    };
    props.contains_key("keys") && props.contains_key("timebase")
}

/// A valid one-key curve built from a curve's own schema, holding `value`.
///
/// Built rather than written down, so it keeps deserialising if the curve's shape
/// ever changes: the timebase and the interpolation are the first names each
/// schema admits, and the key's position is its own first example.
pub fn curve_holding(node: &Value, value: f64) -> Value {
    let props = node.get("properties").expect("a curve has properties");
    let timebase = enum_values(&props["timebase"])
        .first()
        .cloned()
        .expect("a timebase is a closed enum with at least one name");
    let interp = enum_values(&props["interp"])
        .first()
        .cloned()
        .expect("an interpolation is a closed enum with at least one name");
    let key_schema = &props["keys"]["items"];
    let key_props = key_schema["properties"]
        .as_object()
        .expect("a key has fields");
    let mut key = serde_json::Map::new();
    for field in key_props.keys() {
        let value = match key_schema["properties"][field]["type"].as_str() {
            Some("integer") => Value::from(0),
            Some("number") => Value::from(value),
            other => panic!("a key field of type {other:?} is not one this fixture builds"),
        };
        key.insert(field.clone(), value);
    }
    serde_json::json!({
        "timebase": timebase,
        "interp": interp,
        "keys": [Value::Object(key)],
    })
}

/// One curve-bearing property of a schema object, and the name `curves()`
/// reports for it.
///
/// Two shapes exist and both count, because both appear in the IR: a property
/// that *is* a curve (`motion.x`), and a property that is an object whose fields
/// are all curves (`motion.crop`, which contributes four).
pub struct CurveSlot {
    /// The name `Motion::curves` pairs the curve with.
    pub name: String,
    /// Where it lives in the JSON document.
    pub path: Vec<String>,
    /// A one-key curve holding `value`, which is this slot's own number so two
    /// slots can never be confused for one another.
    pub curve: Value,
}

/// Every curve a schema object carries, in declaration order, each built to hold
/// a different value.
pub fn curve_slots(node: &Value, skip: &[&str]) -> Vec<CurveSlot> {
    let mut slots = Vec::new();
    let props = node["properties"]
        .as_object()
        .expect("an object with properties");
    for (name, sub) in props {
        if skip.contains(&name.as_str()) {
            continue;
        }
        if is_curve(sub) {
            let value = 10.0 + slots.len() as f64;
            slots.push(CurveSlot {
                name: name.clone(),
                path: vec![name.clone()],
                curve: curve_holding(sub, value),
            });
            continue;
        }
        // An object whose every field is a curve: a named group of them.
        let Some(fields) = sub.get("properties").and_then(Value::as_object) else {
            continue;
        };
        if fields.is_empty() || !fields.values().all(is_curve) {
            continue;
        }
        for (field, field_schema) in fields {
            let value = 10.0 + slots.len() as f64;
            slots.push(CurveSlot {
                name: format!("{name}.{field}"),
                path: vec![name.clone(), field.clone()],
                curve: curve_holding(field_schema, value),
            });
        }
    }
    slots
}

/// Set the curve at `path` inside `object`, creating the objects along the way.
///
/// The intermediate objects are created rather than expected: the path is derived
/// from the schema's *shape* (`crop` holding `w`), not from a document that
/// already spells it, and a fixture that had to be pre-populated to be written
/// into would be a hand-written list wearing a helper's clothes.
pub fn set_at(object: &mut Value, path: &[String], curve: Value) {
    assert!(!path.is_empty(), "a path of no length sets nothing");
    let mut node = object;
    for (depth, key) in path.iter().enumerate() {
        let map = node.as_object_mut().expect("a path into an object");
        if depth + 1 == path.len() {
            map.insert(key.clone(), curve);
            return;
        }
        node = map
            .entry(key.clone())
            .or_insert_with(|| Value::Object(Default::default()));
    }
}
