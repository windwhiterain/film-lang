//! The two methods of `film_ir::Motion` that decide what gets validated, and
//! what happens when they are wrong.
//!
//! `Motion::is_empty` (model.rs) is the gate on the whole animated-transform
//! block: the validator skips it entirely when it says "nothing here", so an
//! `is_empty` that returned `true` unconditionally would let every motion in
//! every document through untouched, silently, with exit code 0.
//!
//! `Motion::curves` is the opposite failure. It is the list the validator walks
//! to give each issue a `field` path (SPEC C7 — the same `field` discipline W003
//! and E033 were fixed for), so a curve missing from it is a curve that is never
//! checked *and* an issue that could not name it. `Motion.x` connected to
//! nothing is on the SPEC's own list of the old renderer's silent defects; this
//! is the mechanism that keeps that from happening again.
//!
//! # Why nothing here is a hand-written list
//!
//! The obvious test is `assert_eq!(names, vec!["x", "y", "scale", "rotate",
//! "crop.w", "crop.h", "crop.x", "crop.y"])`, and it is exactly the test that
//! rots: the day someone adds `motion.skew`, the list is one short, the
//! assertion fails, and the obvious "fix" is to edit the list — which is a
//! hand-maintained list wearing a test's clothes. The same mistake as the
//! hand-written schema conventions block.
//!
//! So the expected set is *derived from the generated schema*, which `schemars`
//! builds from the type, and the fixtures are built from the same walk. A curve
//! added to `Motion` without appearing in `curves()` is a failing test, and a
//! curve the schema does not know about cannot be named at all.
//!
//! The curves are also given a distinct value each, so the test checks the
//! *pairing* and not merely the set: a `curves()` that returned every name in the
//! right order but attached them to the wrong fields would pass a set comparison
//! and fail this one.

mod support;

use serde_json::Value;
use support::{base_film, curve_slots, field_of, is_curve, issues_with_code, schema};

/// The generated schema's arm for the `motion` filter, with the `op` tag removed
/// so what is left is exactly the `Motion` struct's own fields.
fn motion_fields() -> Value {
    let filters = &schema()["properties"]["tracks"]["items"]["properties"]["clips"]["items"]["properties"]
        ["filters"]["items"];
    let arm = filters["oneOf"]
        .as_array()
        .expect("filters is a union")
        .iter()
        .find(|arm| arm["properties"]["op"]["enum"] == serde_json::json!(["motion"]))
        .expect("the schema has a motion arm");
    let mut fields = arm.clone();
    fields["properties"]
        .as_object_mut()
        .expect("an arm has properties")
        .remove("op");
    fields
}

/// Every curve slot the schema says a motion carries, each holding its own value.
fn slots() -> Vec<support::CurveSlot> {
    curve_slots(&motion_fields(), &[])
}

/// A `motion` filter with a curve in every slot the schema names.
///
/// The one valid, fully populated motion. Every other fixture in this file is
/// derived from it rather than written, which is what keeps a new curve from
/// needing a new hand-written document here.
fn populated() -> (Value, Vec<support::CurveSlot>) {
    let slots = slots();
    let mut filter = serde_json::json!({ "op": "motion" });
    for slot in &slots {
        support::set_at(&mut filter, &slot.path, slot.curve.clone());
    }
    (filter, slots)
}

fn as_motion(filter: Value) -> film_ir::Motion {
    let parsed: film_ir::Filter = serde_json::from_value(filter).expect("the document is valid");
    let film_ir::Filter::Motion(motion) = parsed else {
        panic!("a motion filter parses as a motion filter")
    };
    motion
}

/// `curves()` as a name-to-value map.
///
/// A map and not a list, and the reason is that the schema does not order its
/// properties the way the struct declares them: `schemars` emits them
/// alphabetically, so `crop` comes before `x`. Comparing two ordered lists would
/// be comparing two different orderings and would fail for a reason that has
/// nothing to do with the property under test. The map still catches everything
/// that matters — every name, and each name attached to its own curve.
fn reported(motion: &film_ir::Motion) -> std::collections::BTreeMap<String, f64> {
    motion
        .curves()
        .into_iter()
        .map(|(name, curve)| (name.to_string(), curve.keys[0].value))
        .collect()
}

#[test]
fn the_schema_agrees_with_the_struct_about_what_a_motion_carries() {
    // The precondition for every other test here. If this fails, the walk is
    // wrong and the comparisons below would be comparing two wrong things — so it
    // is stated rather than assumed.
    let slots = slots();
    assert!(
        !slots.is_empty(),
        "the schema says a motion carries no curves at all, which cannot be right"
    );
    for slot in &slots {
        assert!(
            slot.name.contains('.') || is_curve(&motion_fields()["properties"][slot.name.as_str()]),
            "slot `{}` is neither a curve nor a group of curves: the walker is guessing",
            slot.name
        );
    }
}

#[test]
fn motion_reports_every_curve_it_carries() {
    // The ported test, made structural. A motion built from the schema with a
    // curve in every slot must report every one of them, under the name the
    // schema gives it, carrying the value that slot was given.
    let (filter, slots) = populated();
    let motion = as_motion(filter);

    let want: std::collections::BTreeMap<String, f64> = slots
        .iter()
        .map(|s| {
            (
                s.name.clone(),
                s.curve["keys"][0]["value"].as_f64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        reported(&motion),
        want,
        "Motion::curves must name every curve the schema says a motion carries, and \
         attach each to its own field"
    );
    assert!(
        !motion.is_empty(),
        "a motion with a curve in every slot is not empty"
    );
}

#[test]
fn an_empty_motion_reports_no_curves() {
    // The other ported test. An empty motion is not an error — a clip may carry a
    // `Motion` filter with every property absent — it is simply nothing, and both
    // methods have to say so.
    let motion = as_motion(serde_json::json!({ "op": "motion" }));
    assert!(
        motion.is_empty(),
        "a motion with no properties is empty, whatever its schema allows"
    );
    assert!(
        motion.curves().is_empty(),
        "an empty motion must report no curves, or the validator walks keys that are not there"
    );
    assert!(film_ir::Motion::default().is_empty());
    assert!(
        film_ir::Motion::default().curves().is_empty(),
        "the default motion is the empty one"
    );
}

#[test]
fn one_curve_is_enough_to_make_a_motion_non_empty() {
    // The boundary `is_empty` has to get right in both directions. A single curve
    // — even one holding the value the property would have anyway — is a
    // statement, and the validator must visit it.
    //
    // Only the top-level properties are tried one at a time. A group like `crop`
    // cannot hold a single curve at all: its width and height are required, so
    // `{"crop": {"w": …}}` is not a document. That is a property of the type and
    // the next test states it; this one is about the gate.
    for slot in slots().iter().filter(|s| s.path.len() == 1) {
        let mut filter = serde_json::json!({ "op": "motion" });
        support::set_at(&mut filter, &slot.path, slot.curve.clone());
        let motion = as_motion(filter);
        assert!(
            !motion.is_empty(),
            "a motion animating only `{}` is not empty",
            slot.name
        );
        assert_eq!(
            motion.curves().len(),
            1,
            "a motion animating only `{}` must report exactly that one curve",
            slot.name
        );
    }
}

#[test]
fn a_group_of_curves_reports_every_edge_it_carries() {
    // `crop` is the one property that is a group: four edges, two of them
    // required. The two required ones are why the "one curve is enough" test
    // above stops at the top level, and the four are why a walk that only looked
    // for properties which *are* curves would find three of the seven and miss
    // the other four entirely.
    let (filter, slots) = populated();
    let reported = reported(&as_motion(filter));
    let group: Vec<&support::CurveSlot> = slots.iter().filter(|s| s.name.contains('.')).collect();
    assert!(
        group.len() >= 2,
        "the fixture is supposed to contain a group of curves and contains none"
    );
    for slot in &group {
        assert!(
            reported.contains_key(&slot.name),
            "`{}` is a curve the document carries and `curves()` does not report",
            slot.name
        );
    }

    // And the width alone is not a document, which is why the group cannot be
    // filled one edge at a time.
    let mut half = serde_json::json!({ "op": "motion" });
    support::set_at(&mut half, &group[0].path, group[0].curve.clone());
    let parsed: Result<film_ir::Filter, _> = serde_json::from_value(half);
    assert!(
        parsed.is_err(),
        "a crop with one of its two required edges parsed, so the fixture is not \
         describing the type it thinks it is"
    );
}

#[test]
fn every_curve_a_motion_carries_is_reachable_by_the_validator() {
    // The point of `curves()`: each curve it reports is one the validator checks,
    // and one whose issue can say which field it is about.
    //
    // Two keys at the same frame is E028 — the one rule `check_curve` applies to
    // every curve it is handed — so a property missing from `curves()` produces no
    // issue at all, and this fails with "expected E028, got none" rather than
    // with a name that has quietly gone missing.
    //
    // Each document is the fully populated motion with one curve broken, so the
    // surrounding document is always valid and the only difference between
    // iterations is which property is under test.
    let (filter, slots) = populated();
    let bad = serde_json::json!({
        "timebase": "timeline",
        "interp": "linear",
        "keys": [ { "at": 0, "value": 1.0 }, { "at": 0, "value": 2.0 } ],
    });
    for slot in &slots {
        let mut broken = filter.clone();
        support::set_at(&mut broken, &slot.path, bad.clone());
        let mut film = base_film();
        film.tracks[0].clips[0]
            .filters
            .push(serde_json::from_value(broken).expect("a motion filter with a bad curve parses"));

        let report = film_ir::validate(&film);
        let issue = field_of(&report, "E028");
        assert!(
            issue.contains(&format!("motion.{}.keys[", slot.name)),
            "the issue for a bad `{}` must name that property and the key inside it, \
             got `{issue}`",
            slot.name
        );
        assert!(
            issue.starts_with("tracks[0].clips[0].filters[0].motion."),
            "the path must be resolvable into the document, got `{issue}`"
        );
        assert!(
            issue.ends_with(".keys[1].at"),
            "and it must point at the second of the two keys that share a frame, got `{issue}`"
        );
    }
}

#[test]
fn a_curve_the_schema_cannot_see_cannot_be_written() {
    // The other direction, and the reason the fixtures are built from the schema
    // rather than typed: a property that is not in the schema is not in the
    // document, so it cannot be a curve the validator is failing to walk. If this
    // ever stops holding, `curve_slots` is walking a stale tree and every
    // comparison above is against the wrong list.
    let fields = motion_fields()["properties"].clone();
    let walked: Vec<String> = slots().into_iter().map(|s| s.name).collect();
    for (name, sub) in fields.as_object().expect("motion fields") {
        if is_curve(sub) {
            assert!(walked.contains(name), "curve `{name}` was not walked");
        } else if let Some(inner) = sub.get("properties").and_then(|p| p.as_object()) {
            for field in inner.keys() {
                assert!(
                    walked.contains(&format!("{name}.{field}")),
                    "curve `{name}.{field}` was not walked"
                );
            }
        }
    }
}

#[test]
fn an_empty_motion_filter_is_still_reported() {
    // `is_empty` gates the block, so when it says "empty" the validator must say
    // so out loud (E031) rather than skipping the filter in silence. This is the
    // other end of the pair: the previous test proves the gate opens, this proves
    // that it is not an invisible door.
    let mut film = base_film();
    film.tracks[0].clips[0]
        .filters
        .push(film_ir::Filter::Motion(film_ir::Motion::default()));
    let report = film_ir::validate(&film);
    let e031 = issues_with_code(&report, "E031");
    assert_eq!(
        e031.len(),
        1,
        "an empty motion must be reported, not skipped: {}",
        report.render()
    );
    assert_eq!(
        e031[0].field.as_deref(),
        Some("tracks[0].clips[0].filters[0]"),
        "and the issue must point at the filter, which is the thing to delete"
    );
}
