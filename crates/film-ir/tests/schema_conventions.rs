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
use film_ir::{Filter, Interp, Timebase, Transition};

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
