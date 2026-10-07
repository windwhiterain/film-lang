//! The conventions block is derived from the types, and the derivation is pinned.
//!
//! `x-film-lang-conventions` is the only place an agent is told things a JSON
//! Schema cannot say: which transitions are implemented, what the interpolation
//! modes mean, that `Filter` is closed. It used to be a hand-written JSON blob,
//! and the only test covering it asserted that eight keys existed — which is
//! exactly the shape of test that passes while the text lies. A list of names
//! typed next to the enum is a second source of truth with nothing keeping it
//! honest.
//!
//! So the lists are built from [`Interp`], [`Timebase`], [`Transition`] and
//! [`Filter`] instead, and these tests are what makes the derivation real:
//!
//! * **Compile time.** `Interp::ALL`, `Timebase::ALL`, `Transition::all` and
//!   `Filter::all` are exhaustive matches and lists. A new variant is a build
//!   error until each is updated, and the per-mode `interp_note` is an
//!   exhaustive match, so a mode cannot ship without an explanation.
//! * **Run time.** The tests below assert the *content*: that the two
//!   transition lists partition the enum, that the partition agrees with
//!   `require_implemented` (the same answer the validator gives), that every
//!   mode and timebase is named in the prose, and that every `op` the schema
//!   advertises really deserialises.
//!
//! A conventions block that can lie is worse than none, so the last of those is
//! the one that matters most: it reads the advertised names back through serde.

use film_ir::schema::schema_with_notes;
use film_ir::{BlendMode, Filter, Grade, Interp, Timebase, Transition};

fn conventions() -> serde_json::Value {
    schema_with_notes()
        .get("x-film-lang-conventions")
        .cloned()
        .expect("x-film-lang-conventions")
}

fn as_strings(v: &serde_json::Value) -> Vec<String> {
    v.as_array()
        .expect("an array of names")
        .iter()
        .map(|x| x.as_str().expect("a string").to_string())
        .collect()
}

fn wire_name<T: serde::Serialize>(value: &T, tag: &str) -> String {
    serde_json::to_value(value)
        .unwrap()
        .get(tag)
        .and_then(serde_json::Value::as_str)
        .expect("tagged variant")
        .to_string()
}

#[test]
fn the_two_transition_lists_partition_the_enum_exactly() {
    let c = conventions();
    let yes = as_strings(&c["transitions_implemented_v0_1"]);
    let no = as_strings(&c["transitions_declared_but_unimplemented"]);

    let all: Vec<String> = Transition::all()
        .iter()
        .map(|t| wire_name(t, "type"))
        .collect();

    let mut listed = yes.clone();
    listed.extend(no.iter().cloned());
    let mut sorted_listed = listed.clone();
    let mut sorted_all = all.clone();
    sorted_listed.sort();
    sorted_all.sort();
    assert_eq!(
        sorted_listed, sorted_all,
        "every transition must appear exactly once across the two lists"
    );
    assert_eq!(
        listed.len(),
        all.len(),
        "no transition may appear in both lists"
    );
}

#[test]
fn the_implemented_list_agrees_with_the_validator() {
    // The schema must not promise a transition the validator refuses. E019 comes
    // from `require_implemented`, so that is the authority here, not the prose.
    let c = conventions();
    let yes = as_strings(&c["transitions_implemented_v0_1"]);
    let no = as_strings(&c["transitions_declared_but_unimplemented"]);

    for t in Transition::all() {
        let name = wire_name(&t, "type");
        match t.require_implemented() {
            Ok(()) => assert!(yes.contains(&name), "{name} is implemented but unlisted"),
            Err(_) => assert!(
                no.contains(&name),
                "{name} is refused but listed as implemented"
            ),
        }
    }
}

#[test]
fn every_advertised_transition_name_deserialises() {
    // The strongest form of "this list cannot lie": the names the schema hands
    // an agent are fed back through the deserializer the agent will use.
    let c = conventions();
    for name in as_strings(&c["transitions_implemented_v0_1"]) {
        let json = serde_json::json!({ "type": name, "frames": 12 });
        let parsed: Result<Transition, _> = serde_json::from_value(json);
        assert!(
            parsed.is_ok(),
            "`{name}` is advertised but does not deserialize"
        );
    }
    for name in as_strings(&c["transitions_declared_but_unimplemented"]) {
        let json = serde_json::json!({ "type": name, "frames": 12, "color": "black" });
        let parsed: Result<Transition, _> = serde_json::from_value(json);
        assert!(
            parsed.is_ok(),
            "`{name}` is advertised but does not deserialize"
        );
    }
}

#[test]
fn every_interp_mode_is_named_in_the_conventions() {
    let text = conventions()["curve_interp"]
        .as_str()
        .expect("curve_interp is prose")
        .to_string();
    for mode in Interp::ALL {
        assert!(
            text.contains(&format!("`{}`", mode.name())),
            "interp mode `{}` is missing from the conventions: {text}",
            mode.name()
        );
    }
}

#[test]
fn every_timebase_is_named_in_the_conventions() {
    let text = conventions()["curve_timebase"]
        .as_str()
        .expect("curve_timebase is prose")
        .to_string();
    for base in Timebase::ALL {
        assert!(
            text.contains(&format!("`{}`", base.name())),
            "timebase `{}` is missing from the conventions: {text}",
            base.name()
        );
    }
}

#[test]
fn the_closed_filter_claim_names_every_op_and_no_others() {
    let text = conventions()["no_raw_ffmpeg"]
        .as_str()
        .expect("no_raw_ffmpeg is prose")
        .to_string();
    let ops: Vec<String> = Filter::all().iter().map(|f| wire_name(f, "op")).collect();
    for op in &ops {
        assert!(
            text.contains(&format!("`{op}`")),
            "op `{op}` exists but the closed-enum claim does not name it: {text}"
        );
    }
    assert!(
        text.contains(&format!("{} ops", ops.len())),
        "the claim must state how many ops there are; got: {text}"
    );
    assert!(
        text.contains("no passthrough"),
        "the claim must still say there is no arbitrary-filter escape hatch: {text}"
    );
}

#[test]
fn every_advertised_filter_op_deserialises() {
    // The strongest form of "this list cannot lie": each op the schema names is
    // serialised and fed straight back through the deserializer, so the name in
    // the prose is the name that goes on the wire and comes back.
    let c = conventions();
    let text = c["no_raw_ffmpeg"].as_str().expect("prose").to_string();
    for f in Filter::all() {
        let json = serde_json::to_value(&f).expect("serialise");
        let op = json
            .get("op")
            .and_then(serde_json::Value::as_str)
            .expect("every op is tagged")
            .to_string();
        assert!(
            text.contains(&format!("`{op}`")),
            "`{op}` exists but the closed-enum claim does not name it: {text}"
        );
        let back: Filter = serde_json::from_value(json).expect("round-trip");
        assert_eq!(back, f, "`{op}` did not survive a serde round-trip");
    }
}

/// The generated schema is an *independent* witness: it is built by schemars
/// straight from the serde attributes, so it enumerates every variant whether or
/// not anyone remembered to list it. Cross-checking the conventions block
/// against it is what makes "someone forgot to update the list" a failing test
/// instead of a silently wrong schema.
fn tags_in_schema(tag: &str) -> std::collections::BTreeSet<String> {
    fn walk(node: &serde_json::Value, tag: &str, out: &mut std::collections::BTreeSet<String>) {
        use serde_json::Value;
        match node {
            Value::Object(map) => {
                if let Some(Value::Object(props)) = map.get("properties") {
                    if let Some(Value::Array(values)) = props.get(tag).and_then(|t| t.get("enum")) {
                        for v in values {
                            if let Some(s) = v.as_str() {
                                out.insert(s.to_string());
                            }
                        }
                    }
                }
                for v in map.values() {
                    walk(v, tag, out);
                }
            }
            Value::Array(items) => {
                for v in items {
                    walk(v, tag, out);
                }
            }
            _ => {}
        }
    }

    let root = serde_json::to_value(film_ir::schema::film_schema()).expect("schema json");
    let mut out = std::collections::BTreeSet::new();
    walk(&root, tag, &mut out);
    out
}

#[test]
fn the_conventions_name_exactly_the_filter_ops_the_schema_admits() {
    let from_schema = tags_in_schema("op");
    let from_conventions: std::collections::BTreeSet<String> =
        Filter::all().iter().map(|f| wire_name(f, "op")).collect();
    assert!(
        !from_schema.is_empty(),
        "the schema must expose filter ops, or this check is vacuous"
    );
    assert_eq!(
        from_conventions, from_schema,
        "the conventions and the generated schema disagree about the op set; \
         a filter was added without being listed in Filter::all(), or listed \
         without existing"
    );
}

#[test]
fn the_two_transition_lists_name_exactly_what_the_schema_admits() {
    let from_schema = tags_in_schema("type");
    let c = conventions();
    let mut from_conventions: std::collections::BTreeSet<String> =
        as_strings(&c["transitions_implemented_v0_1"])
            .into_iter()
            .collect();
    from_conventions.extend(as_strings(&c["transitions_declared_but_unimplemented"]));
    assert!(
        !from_schema.is_empty(),
        "the schema must expose transitions, or this check is vacuous"
    );
    assert_eq!(
        from_conventions, from_schema,
        "the conventions and the generated schema disagree about the transition set; \
         a transition was added without being listed in Transition::all(), or listed \
         without existing"
    );
}

/// SPEC C2: the effect set is closed. Checked against the schema rather than
/// asserted in prose, because "no passthrough for arbitrary filter strings" is
/// a claim that is only true if every arm of the union is tagged with one of the
/// ops — and an untagged arm, or an arm with a free-form expression field, would
/// be exactly the hole the conventions block denies exists.
#[test]
fn every_filter_arm_is_tagged_with_exactly_one_op() {
    let filters = serde_json::to_value(film_ir::schema::film_schema()).expect("schema json")
        ["properties"]["tracks"]["items"]["properties"]["clips"]["items"]["properties"]["filters"]
        ["items"]
        .clone();
    let arms = filters["oneOf"].as_array().expect("filters is a union");
    assert_eq!(
        arms.len(),
        Filter::all().len(),
        "the schema's union and Filter::all() must have one arm per op"
    );
    for arm in arms {
        let ops = arm["properties"]["op"]["enum"]
            .as_array()
            .unwrap_or_else(|| panic!("an arm is not tagged with a single op: {arm}"));
        assert_eq!(
            ops.len(),
            1,
            "an op must be a closed set of one, not a choice: {arm}"
        );
        assert!(
            arm["required"]
                .as_array()
                .is_some_and(|r| r.iter().any(|v| v == "op")),
            "the op tag must be required or an arm is reachable without one: {arm}"
        );
    }
}

// ===========================================================================
// The lists the authoring surface publishes
// ===========================================================================

/// Every blend mode the conventions name is a mode the enum has, every mode the
/// enum has is named, and the whole list deserialises.
///
/// The third half is the one that matters, and it is the same argument as the
/// filter ops above: a name in prose is a promise to an agent that this string
/// is what goes on the wire. Read it back through the deserializer or it is only
/// a list of words.
#[test]
fn the_blend_mode_list_is_the_enum_and_every_one_of_them_deserialises() {
    let c = conventions();
    let listed = as_strings(&c["blend_modes"]);

    let mut from_enum: Vec<String> = BlendMode::ALL
        .iter()
        .map(|m| m.name().to_string())
        .collect();
    let mut sorted_listed = listed.clone();
    let mut sorted_enum = from_enum.clone();
    sorted_listed.sort();
    sorted_enum.sort();
    assert_eq!(
        sorted_listed, sorted_enum,
        "the conventions and BlendMode::ALL disagree about the mode set"
    );
    assert_eq!(listed.len(), from_enum.len(), "a mode may not appear twice");

    for mode in &listed {
        let parsed: Result<BlendMode, _> = serde_json::from_value(serde_json::json!(mode));
        assert!(
            parsed.is_ok(),
            "`{mode}` is advertised as a blend mode but does not deserialize"
        );
    }
    // The schema admits exactly these, read from the generated JSON Schema rather
    // than from the type, so a mode added without listing it is a failing test.
    // A defaulted enum lands in the schema under `allOf`, so both spellings of
    // "here is the set" are read; a helper that only understood one of them would
    // compare an empty set against the real one and pass.
    let blend_schema = &serde_json::to_value(film_ir::schema::film_schema()).expect("schema json")
        ["properties"]["tracks"]["items"]["properties"]["clips"]["items"]["properties"]["blend"];
    let from_schema: std::collections::BTreeSet<String> =
        enum_values(blend_schema).into_iter().collect();
    assert!(
        !from_schema.is_empty(),
        "the schema must publish the blend vocabulary, or this check is vacuous: {blend_schema}"
    );
    assert_eq!(
        from_schema,
        from_enum
            .iter()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>(),
        "the generated schema and the conventions disagree about the blend modes"
    );
}

/// Every `enum` a schema node states, at any depth below it.
///
/// `schemars` splits a unit enum whose variants carry doc comments into a `oneOf`
/// of single-value arms, and writes a defaulted one under `allOf`, so a reader
/// that only looks for a top-level `enum` finds nothing and concludes — wrongly —
/// that the set is empty. Walking both is what makes this check non-vacuous.
fn enum_values(node: &serde_json::Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(values) = node.get("enum").and_then(serde_json::Value::as_array) {
        out.extend(values.iter().filter_map(|v| v.as_str().map(str::to_string)));
    }
    for key in ["allOf", "oneOf", "anyOf"] {
        if let Some(arms) = node.get(key).and_then(serde_json::Value::as_array) {
            for arm in arms {
                out.extend(enum_values(arm));
            }
        }
    }
    out
}

/// Every grade knob the conventions name is a knob the type has, with the neutral
/// value that type says, and naming it twice is a contradiction.
#[test]
fn the_grade_knob_list_is_the_type_and_its_neutral_values() {
    let c = conventions();
    let listed = c["grade_knobs"].as_array().expect("grade_knobs is a list");
    let from_type = Grade::declared_neutrals();
    assert_eq!(
        listed.len(),
        from_type.len(),
        "the conventions list {} knobs and the type has {}",
        listed.len(),
        from_type.len()
    );

    let mut names = std::collections::BTreeSet::new();
    for (entry, (name, neutral)) in listed.iter().zip(from_type.iter()) {
        assert_eq!(
            entry["knob"],
            serde_json::json!(name),
            "knob order must match the type"
        );
        assert_eq!(
            entry["neutral"],
            serde_json::json!(neutral),
            "knob `{name}`: the schema tells an agent the wrong value for leaving it out"
        );
        assert!(
            names.insert(*name),
            "knob `{name}` is listed twice, and two neutrals would be two answers"
        );
    }
    // Every knob the type has must be in the schema's clip object, or the list is
    // describing something the document cannot express.
    let clip_props = &serde_json::to_value(film_ir::schema::film_schema()).expect("schema json")["properties"]
        ["tracks"]["items"]["properties"]["clips"]["items"]["properties"];
    let grade = &clip_props["grade"]["properties"];
    for (name, _) in &from_type {
        assert!(
            grade.get(*name).is_some(),
            "grade knob `{name}` exists in the type but the schema does not accept it"
        );
    }
    // And nothing in that object that the type does not have, which would be a
    // field an agent can write and no rule can name.
    let declared: std::collections::BTreeSet<&str> = from_type.iter().map(|(n, _)| *n).collect();
    let published: std::collections::BTreeSet<&str> = grade
        .as_object()
        .expect("grade is an object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        published, declared,
        "the schema's grade object and the type's knob list disagree"
    );
}

/// The five new fields are all named, and each one's prose states the rule that
/// refuses the mistake rather than only saying the field exists.
#[test]
fn each_new_field_states_its_own_rule() {
    let c = conventions();
    for (key, code) in [
        ("track_order", "E034"),
        ("layer_opacity", "E035"),
        ("grade", "E036"),
        ("pivot", "E039"),
    ] {
        let text = c[key].as_str().expect("prose").to_string();
        assert!(
            text.contains(code),
            "conventions for `{key}` must name {code}, the code that refuses the mistake: {text}"
        );
    }
    // E037 is the overlap between the grade block and the old filter, so it is
    // named in the grade prose.
    assert!(
        c["grade"].as_str().expect("prose").contains("E037"),
        "the grade prose must name E037, the knob named in two places"
    );
}

/// The blend prose and the blend list agree, so the sentence that explains the
/// field cannot be describing a vocabulary the machine-readable list beside it
/// does not have.
#[test]
fn the_blend_prose_agrees_with_the_blend_list() {
    let c = conventions();
    let text = c["blend"].as_str().expect("prose");
    assert!(
        text.contains("blend_modes"),
        "the blend prose must point at the derived list rather than restate it: {text}"
    );
    assert!(
        !text.contains("normal"),
        "the blend prose must not restate any mode name; the list beside it is the \
         one source, and prose that copies it is a second one: {text}"
    );
}
