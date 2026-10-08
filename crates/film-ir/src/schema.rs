//! JSON Schema export.
//!
//! An agent that cannot see the shape of the IR will invent one. This emits
//! the authoritative schema so `film-lang schema` is the thing a skill file
//! points at, rather than a prose description that drifts.

use crate::anim::{Interp, Timebase};
use crate::model::{BlendMode, Film, Filter, Grade, Transition};
use schemars::{SchemaGenerator, r#gen::SchemaSettings, schema::RootSchema};
use serde::Serialize;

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

/// The variant's name **as it appears on the wire**, read back out of serde.
///
/// Derived rather than written down, because a hand-written spelling is a
/// second source of truth for something serde already decides: the day the two
/// disagree, the schema tells an agent to write a document that will not
/// deserialize. `tag` is the `#[serde(tag = ...)]` key — `op` for [`Filter`],
/// `type` for [`Transition`].
///
/// Returns an empty string only if the value does not carry the tag at all,
/// which for these two enums cannot happen.
fn wire_name<T: Serialize>(value: &T, tag: &str) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| {
            v.get(tag)
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default()
}

/// What each interpolation mode actually does, appended to its name.
///
/// Exhaustive on purpose: the list of modes is derived from [`Interp::ALL`], so
/// a new mode with no explanation here is a **build error** rather than a mode
/// the schema advertises without saying what it does.
fn interp_note(mode: Interp) -> &'static str {
    match mode {
        Interp::Linear => "",
        Interp::BSpline => " (Cox-de Boor; never leaves the hull of its keys)",
        Interp::Discrete => {
            " (step function — the only mode that expresses unevenly spaced step values)"
        }
    }
}

/// Join a list the way a sentence reads: `a`, `b`, or `c`.
fn or_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [only] => only.clone(),
        _ => format!(
            "{}, or {}",
            items[..items.len() - 1].join(", "),
            items[items.len() - 1]
        ),
    }
}

/// The same schema plus the guidance an agent needs but a JSON Schema cannot
/// express. Emitted alongside so nobody has to keep two sources in sync.
pub fn schema_with_notes() -> serde_json::Value {
    // Derived from the types, not restated: every list below that enumerates a
    // vocabulary is built from the enum it describes. A hand-written list here
    // is a list that stops being true, and nothing in the build notices.
    let (implemented, unimplemented): (Vec<String>, Vec<String>) =
        Transition::all()
            .iter()
            .fold((Vec::new(), Vec::new()), |(mut yes, mut no), t| {
                // `require_implemented` is the same answer the validator gives
                // (E019), so the schema cannot promise a transition the
                // validator refuses.
                if t.require_implemented().is_ok() {
                    yes.push(wire_name(t, "type"));
                } else {
                    no.push(wire_name(t, "type"));
                }
                (yes, no)
            });

    let ops: Vec<String> = Filter::all().iter().map(|f| wire_name(f, "op")).collect();

    // The blend vocabulary, read back out of the enum the way `ops` is. A
    // hand-written list of fifteen mode names is a second source of truth for
    // something the type already says, and the sixteenth mode is exactly the case
    // a hand-written list gets wrong.
    let blend_modes: Vec<String> = BlendMode::ALL
        .iter()
        .map(|m| m.name().to_string())
        .collect();

    // Every grade knob with the value that leaves it doing nothing. Derived, for
    // the same reason: a list of six names typed beside the struct is a list that
    // stops being true the moment a seventh knob is added, and an agent that is
    // told the wrong neutral value writes a grade that is not the identity.
    let grade: Vec<serde_json::Value> = Grade::declared_neutrals()
        .into_iter()
        .map(|(name, neutral)| serde_json::json!({ "knob": name, "neutral": neutral }))
        .collect();

    let interps = or_list(
        &Interp::ALL
            .iter()
            .map(|m| format!("`{}`{}", m.name(), interp_note(*m)))
            .collect::<Vec<_>>(),
    );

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
                "transitions_implemented_v0_1": implemented,
                "transitions_declared_but_unimplemented": unimplemented,
                "audit": "Set `intent` on every clip. It is what makes a cut reviewable later.",
                "no_raw_ffmpeg": format!(
                    "Filter is a closed enum with {} ops: {}. There is no passthrough for \
                     arbitrary filter strings.",
                    ops.len(),
                    ops.iter().map(|o| format!("`{o}`")).collect::<Vec<_>>().join(", ")
                ),
                "animation": "A clip's animated transform is `filters: [ { motion: { x, y, scale, rotate, crop } } ]`. \
                              Each property is an independent curve. A motion curve and a static Crop/Scale/Rotate on the \
                              same clip are mutually exclusive (E032) — their composition order is undefined.",
                "curve_timebase": format!(
                    "`{}` keys are frames on the film timeline. `{}` keys are positions \
                     inside the asset, so `src_in = 10` makes key 20 the clip's tenth frame. \
                     Keys are frames, never seconds, and may be unevenly spaced.",
                    Timebase::Timeline.name(),
                    Timebase::SourceFrame.name()
                ),
                "curve_interp": format!("{interps}."),
                "curve_timing": "Curves are evaluated in Rust and lowered to frame-exact trim segments before ffmpeg \
                                 runs. Do not try to express animation as a filter string.",
                "speed": "`speed` and `speed_curve` are mutually exclusive (E030). `clip speed` clears the curve when it \
                          sets a scalar.",
                "track_order": "`order` on a video track decides which track paints over which, ascending, and \
                                nothing else does — not the order the tracks appear in the file, not their ids. Two \
                                video tracks sharing an `order` is E034: a z-order both of them claim is a \
                                document that does not say what it means, so it is refused rather than tie-broken. \
                                On an `audio` or `caption` track `order` is carried and ignored: beds are summed and \
                                cues are drawn in track order, so neither has a z-order to be ambiguous about.",
                "layer_opacity": "`opacity` runs 0.0 to 1.0 and is NOT the same knob as a transition's weight. \
                                  A join multiplies its own weight into the layer's opacity, so a clip can be held \
                                  at half opacity through a dissolve that is simultaneously at half weight. Outside \
                                  0..=1 is E035.",
                "blend_modes": blend_modes,
                "blend": "A closed enum of blend modes, listed in `blend_modes` and derived from the type \
                          rather than written out, so a mode added without a name here cannot happen. Inside a \
                          transition the join's own mode is used instead — a dissolve is a cross-fade, not a mode \
                          the clip chose — and outside one `blend` is the mode the clip composites with. It is \
                          multiplied into the same weight a join would apply, so a `screen` layer under a \
                          half-weight dissolve is a screen at half strength.",
                "grade_knobs": serde_json::Value::Array(grade),
                "grade": "Each entry of `grade` is a knob named once, as `value` (a constant) or `curve` (the same \
                          parameter over the clip). The two are mutually exclusive (E036): there is no defined way to \
                          hold a curve at a value the curve also passes through. Omitting a knob leaves it at the \
                          `neutral` listed beside it, and omitting the whole block is the same as every knob being \
                          neutral. `brightness`, `contrast`, `saturation` and `gamma` are also reachable as scalars \
                          on a `color_adjust` filter; naming one in both places is E037, and `grade` is the superset.",
                "pivot": "`pivot` is the centre a clip's scale and rotation happen about, as a fraction of the \
                          clip's window — so `{x: 0.5, y: 0.5}` is exactly the centre of whatever part of the source \
                          is visible, and is the same picture as naming no pivot at all. It is normalised rather than \
                          counted in pixels because a quarter-size contact sheet is the same film frame at another \
                          size: a pivot in pixels would be a quarter of itself there. Only `scale` and `rotate` read \
                          it, so a pivot on a clip with neither is E039 rather than a field that does nothing.",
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

    /// The version is pinned to a literal on purpose, and the bump is not
    /// cosmetic.
    ///
    /// An old binary reading a newer document does not fail: `serde` ignores the
    /// fields it has never heard of, so `track.order`, `clip.opacity`,
    /// `clip.blend`, `clip.grade` and `clip.pivot` all vanish and the renderer
    /// produces a *different film* with exit code 0. Nothing downstream can
    /// notice, because there is no error to notice — which is why the only
    /// defence is that the version string is compared exactly, and why adding a
    /// field means adding a version.
    /// `film-lang/4` added `media.colour`. The literal is written out rather
    /// than compared against the constant it is meant to pin, because a test
    /// that reads `assert_eq!(SCHEMA_VERSION, SCHEMA_VERSION)` passes through a
    /// version bump with nothing changed — which is the one event this test
    /// exists to notice.
    #[test]
    fn schema_states_its_version() {
        assert_eq!(SCHEMA_VERSION, "film-lang/4");
    }

    /// The other half of the same claim: a document written for an older build is
    /// *refused*, not quietly rendered. `/3` exists because of `/1`'s tracks
    /// having no `order` and no way to name a blend mode, so an old document is
    /// one this build cannot honestly render — and saying so is better than
    /// rendering it as something it did not ask for.
    #[test]
    fn a_document_from_an_older_build_is_refused_r_than_rendered() {
        for older in ["film-lang/1", "film-lang/2", "film-lang/3"] {
            let film = Film {
                schema_version: older.to_string(),
                ..Film::default()
            };
            let report = crate::validate::validate(&film);
            let issue = report
                .issues
                .iter()
                .find(|i| i.code == "E001")
                .unwrap_or_else(|| panic!("{older} must be refused, got {:?}", report.render()));
            assert!(
                issue.message.contains(older) && issue.message.contains(SCHEMA_VERSION),
                "E001 must name both versions so an agent can see what it is holding: {}",
                issue.message
            );
        }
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
            "track_order",
            "layer_opacity",
            "blend_modes",
            "grade_knobs",
            "grade",
            "pivot",
            "frame_sequence",
            "frame_sequence_width",
            "frame_sequence_frames",
        ] {
            assert!(c.get(key).is_some(), "conventions are missing `{key}`");
        }
    }
}
