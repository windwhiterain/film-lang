//! JSON Schema export.
//!
//! An agent that cannot see the shape of the IR will invent one. This emits
//! the authoritative schema so `film-lang schema` is the thing a skill file
//! points at, rather than a prose description that drifts.

use crate::model::Film;
use schemars::{SchemaGenerator, r#gen::SchemaSettings, schema::RootSchema};

/// Draft 2020-12 schema for the whole document, with subschemas inlined.
///
/// Inlining matters here: a `$ref` soup is technically correct and useless to
/// an agent reading the schema to learn the shape.
pub fn film_schema() -> RootSchema {
    // `SchemaSettings` is `#[non_exhaustive]`, so build it by mutation.
    let mut settings = SchemaSettings::default();
    settings.inline_subschemas = true;
    SchemaGenerator::new(settings).into_root_schema_for::<Film>()
}

/// The same schema plus the guidance an agent needs but a JSON Schema cannot
/// express. Emitted alongside so nobody has to keep two sources in sync.
pub fn schema_with_notes() -> serde_json::Value {
    let mut root = serde_json::to_value(film_schema()).unwrap_or_default();
    if let Some(obj) = root.as_object_mut() {
        obj.insert(
            "$comment".to_string(),
            serde_json::json!(
                "film-lang IR. Frames are the only time unit. Never write an ffmpeg argument \
                 into this document — the renderer compiles IR to ffmpeg deterministically, and \
                 an agent that hand-writes filters loses reproducibility."
            ),
        );
        obj.insert(
            "x-film-lang-conventions".to_string(),
            serde_json::json!({
                "ids": "Asset ids and clip ids are unique within a film. Clips reference assets by id.",
                "time": "at / transition frames use meta.fps. src_in / src_out use the referenced asset's own rate.",
                "captions": "A clip with caption.text belongs on a track of kind `caption` and must not name an asset.",
                "transitions": "transition_in describes the join with the PREVIOUS clip on the same track.",
                "transitions_implemented_v0_1": ["cut", "dissolve", "fade_to_black", "fade_from_black"],
                "transitions_declared_but_unimplemented": ["wipe", "dip_to_color"],
                "audit": "Set `intent` on every clip. It is what makes a cut reviewable later.",
                "no_raw_ffmpeg": "Filter is a closed enum. There is no passthrough for arbitrary filter strings.",
                "animation": "A clip's animated transform is `filters: [ { motion: { x, y, scale, rotate, crop } } ]`. \
                              Each property is an independent curve. A motion curve and a static Crop/Scale/Rotate on the \
                              same clip are mutually exclusive (E032) — their composition order is undefined.",
                "curve_timebase": "`timeline` keys are frames on the film timeline. `source_frame` keys are positions \
                                   inside the asset, so `src_in = 10` makes key 20 the clip's tenth frame. Keys are \
                                   frames, never seconds, and may be unevenly spaced.",
                "curve_interp": "`linear`, `b_spline` (Cox-de Boor; never leaves the hull of its keys), or `discrete` \
                                  (step function — the only mode that expresses unevenly spaced step values).",
                "curve_timing": "Curves are evaluated in Rust and lowered to frame-exact trim segments before ffmpeg \
                                 runs. Do not try to express animation as a filter string.",
                "speed": "`speed` and `speed_curve` are mutually exclusive (E030). `clip speed` clears the curve when it \
                          sets a scalar.",
                "frame_sequence": "A `frame_sequence` asset's `path` is a printf pattern over a directory of stills, \
                                  e.g. `render/frame_%05d.png` — not the directory. `film-lang asset add --sequence` \
                                  derives the pattern from the files and accepts either spelling.",
                "frame_sequence_width": "The digit width must match the files. An unpadded sequence \
                                         (`frame_1.png .. frame_24.png`) spans two widths and needs a bare `%d`; a \
                                         fixed width would silently match only part of it.",
                "frame_sequence_frames": "`frames` records how many files the scan actually found. The validator \
                                          compares it against the declared length (E033) and `run` refuses to render \
                                          when a frame in the used range is missing."
            }),
        );
    }
    root
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::SCHEMA_VERSION;

    #[test]
    fn schema_is_serializable_json() {
        let s = serde_json::to_string(&film_schema()).unwrap();
        assert!(s.starts_with('{'), "schema must be a JSON object");
    }

    #[test]
    fn schema_describes_a_film_with_the_expected_core_fields() {
        let v = serde_json::to_value(film_schema()).unwrap();
        let props = v.get("properties").unwrap();
        for field in [
            "schema_version",
            "meta",
            "assets",
            "tracks",
            "audio",
            "output",
        ] {
            assert!(props.get(field).is_some(), "schema is missing `{field}`");
        }
    }

    #[test]
    fn fps_is_schemaed_as_a_readable_string_not_an_object() {
        let v = serde_json::to_value(film_schema()).unwrap();
        let fps = &v["properties"]["meta"]["properties"]["fps"];
        assert_eq!(
            fps["type"], "string",
            "fps must stay a readable rational string"
        );
    }

    #[test]
    fn schema_states_its_version() {
        assert_eq!(SCHEMA_VERSION, "film-lang/1");
    }

    #[test]
    fn notes_survive_serialization() {
        let v = schema_with_notes();
        assert!(v.get("$comment").is_some());
        assert!(
            v.get("x-film-lang-conventions").is_some(),
            "agent-facing conventions must be present"
        );
    }

    #[test]
    fn the_conventions_cover_animation_and_sequences() {
        // An agent reading only the schema would otherwise guess that `path`
        // holds a directory and that a curve key is a timestamp.
        let v = schema_with_notes();
        let c = v.get("x-film-lang-conventions").expect("conventions");
        for key in [
            "animation",
            "curve_timebase",
            "curve_interp",
            "curve_timing",
            "speed",
            "frame_sequence",
            "frame_sequence_width",
            "frame_sequence_frames",
        ] {
            assert!(c.get(key).is_some(), "conventions are missing `{key}`");
        }
    }
}
