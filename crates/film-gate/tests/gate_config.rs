//! Gate thresholds as a document.
//!
//! The failure mode this file is about is the one a config file creates and
//! nothing else does: a document that **parses** and then quietly makes a gate
//! unreachable. An unknown key is the obvious case and is an error. The subtle
//! one is a legal-looking *value* — `-1` on a tolerance, `1e400` on a duration
//! — which parses, merges, and leaves the gate permanently silent while the
//! report says it passed.
//!
//! | # | claim |
//! |---|---|
//! | 1 | a partial file is legal, and the fields it omits keep their defaults |
//! | 2 | an unknown key is an error naming the file |
//! | 3 | a missing file is an error, not an empty config |
//! | 4 | `run` replaces the gate list, matching `--only` |
//! | 5 | an unknown gate name is an error |
//! | 6 | `pop_error` below `pop_warn` is an error |
//! | 7 | every duration field rejects a negative value |
//! | 8 | every duration field rejects a value that overflows to infinity |
//! | 9 | both ratio fields reject a value outside `0..=1` |
//! | 10 | the key list the CLI quotes matches the struct |
//! | 11 | the limits in force are reported, so "it passed" is checkable |

mod support;

use film_gate::{ConfigError, GateConfig, GateOptions};
use support::{scratch, work_dir};

/// Merge a JSON document written to a real file, the way the CLI does.
///
/// One directory per test: the harness runs these in parallel threads and they
/// all name their file `gate.json`.
fn merge(json: &str) -> Result<GateOptions, ConfigError> {
    let name = std::thread::current()
        .name()
        .expect("a test thread is named")
        .to_string();
    let dir = scratch(&name);
    let path = dir.join("gate.json");
    std::fs::write(&path, json).expect("the config is written");
    let mut opts = GateOptions::default();
    GateConfig::apply_file(&path, &mut opts)?;
    Ok(opts)
}

#[test]
fn a_partial_file_is_legal_and_the_fields_it_omits_keep_their_defaults() {
    let opts = merge(r#"{ "loudness_tolerance_lu": 2.5 }"#).expect("one field is a legal file");
    assert_eq!(opts.loudness_tolerance_lu, 2.5);
    assert_eq!(
        (
            opts.pop_warn,
            opts.pop_error,
            opts.black_min_secs,
            opts.freeze_min_secs,
            opts.strict_captions
        ),
        (0.35, 0.60, 0.10, 1.00, false),
        "absent means the default stands, not zero — a config that raises one \
         threshold must not disarm the other four"
    );
    assert_eq!(opts.run, film_gate::all_gates());
}

#[test]
fn an_unknown_key_is_an_error_naming_the_file() {
    let err = merge(r#"{ "black_seconds": 0.5 }"#).expect_err("the key names no threshold");
    let text = err.to_string();
    assert!(
        text.contains("gate.json"),
        "the error names the file: {text}"
    );
    assert!(text.contains("black_seconds"), "and the key: {text}");
}

#[test]
fn a_missing_file_is_an_error_rather_than_an_empty_config() {
    let missing = work_dir().join("gate_config_absent").join("nope.json");
    let _ = std::fs::remove_dir_all(missing.parent().expect("a parent"));
    let mut opts = GateOptions::default();
    let err = GateConfig::apply_file(&missing, &mut opts).expect_err("the file is not there");
    assert!(
        matches!(err, ConfigError::Read { .. }),
        "a missing file must not fall back to the defaults: {err:?}"
    );
}

#[test]
fn run_replaces_the_gate_list_rather_than_extending_it() {
    let opts = merge(r#"{ "run": ["loudness"] }"#).expect("a gate list is legal");
    assert_eq!(
        opts.run,
        vec!["loudness".to_string()],
        "the same semantics as `--only`: the list is what will run, not what \
         will also run"
    );
}

#[test]
fn a_leading_utf8_bom_is_stripped_rather_than_rejected() {
    // `Set-Content -Encoding UTF8` and several editors write a BOM, and
    // `serde_json` reports that as "expected value at line 1 column 1" — an
    // error that points nowhere near the cause.
    let dir = scratch("a_leading_utf8_bom_is_stripped_rather_than_rejected");
    let path = dir.join("gate.json");
    std::fs::write(&path, "\u{feff}{\"loudness_tolerance_lu\": 2.5}")
        .expect("the config is written");
    let mut opts = GateOptions::default();
    GateConfig::apply_file(&path, &mut opts).expect("a BOM is not a syntax error");
    assert_eq!(opts.loudness_tolerance_lu, 2.5);
}

#[test]
fn a_gate_name_that_does_not_exist_is_an_error() {
    let err = merge(r#"{ "run": ["loudness", "sparkle"] }"#).expect_err("sparkle is not a gate");
    let text = err.to_string();
    assert!(text.contains("sparkle"), "{text}");
    assert!(
        text.contains("loudness"),
        "the error lists what it could have said: {text}"
    );
}

#[test]
fn pop_error_below_pop_warn_is_an_error() {
    let err = merge(r#"{ "pop_warn": 0.9, "pop_error": 0.2 }"#)
        .expect_err("an error threshold under the warning threshold can never fire");
    assert!(matches!(err, ConfigError::InvertedPop { .. }), "{err:?}");
}

// ---------------------------------------------------------------------------
// Value domain, one test per threshold
// ---------------------------------------------------------------------------

#[test]
fn black_min_secs_rejects_a_negative_value() {
    // Negative: every span is longer than the limit, so `black_frame` fires on
    // every rendered frame, including a perfectly good one.
    let err = merge(r#"{ "black_min_secs": -1 }"#).expect_err("negative seconds");
    assert!(err.to_string().contains("black_min_secs"), "{err}");
}

#[test]
fn freeze_min_secs_rejects_a_negative_value() {
    let err = merge(r#"{ "freeze_min_secs": -0.5 }"#).expect_err("negative seconds");
    assert!(err.to_string().contains("freeze_min_secs"), "{err}");
}

#[test]
fn loudness_tolerance_lu_rejects_a_negative_value() {
    // The sharpest one: `delta <= -1.0` is never true, so the loudness gate can
    // never report anything and the report says it passed.
    let err = merge(r#"{ "loudness_tolerance_lu": -1 }"#).expect_err("a negative tolerance");
    assert!(err.to_string().contains("loudness_tolerance_lu"), "{err}");
}

#[test]
fn black_min_secs_rejects_a_value_that_overflows_to_infinity() {
    // `serde_json` rejects this as "number out of range" while parsing, so the
    // gate cannot be disabled — but the error is serde's, and it does not say
    // which threshold or what was wanted. The claim pinned here is the one that
    // matters: an overflowing value never reaches the options.
    let mut opts = GateOptions::default();
    let dir = scratch("black_min_secs_rejects_a_value_that_overflows_to_infinity");
    let path = dir.join("gate.json");
    std::fs::write(&path, r#"{ "black_min_secs": 1e400 }"#).expect("the config is written");
    GateConfig::apply_file(&path, &mut opts).expect_err("infinity is not a duration");
    assert_eq!(
        opts.black_min_secs, 0.10,
        "an unusable threshold must not become a limit that can never fire"
    );
}

#[test]
fn a_hand_built_config_carrying_infinity_is_rejected_by_name() {
    // The parse-time rejection above is serde's accident-of-implementation;
    // this is the check that is ours. A `GateConfig` that reaches `merge_into`
    // from anywhere but the parser gets the error that names the field.
    let cfg = GateConfig {
        freeze_min_secs: Some(f64::INFINITY),
        ..Default::default()
    };
    let mut opts = GateOptions::default();
    let err = cfg
        .merge_into("infinity.json", &mut opts)
        .expect_err("infinity is not a duration");
    let text = err.to_string();
    assert!(
        text.contains("freeze_min_secs"),
        "the error names the field: {text}"
    );
    assert!(text.contains("finite"), "and says what was wanted: {text}");
    assert_eq!(opts.freeze_min_secs, 1.00);
}

#[test]
fn freeze_min_secs_rejects_a_value_that_overflows_to_infinity() {
    let mut opts = GateOptions::default();
    let dir = scratch("freeze_min_secs_rejects_a_value_that_overflows_to_infinity");
    let path = dir.join("gate.json");
    std::fs::write(&path, r#"{ "freeze_min_secs": 1e400 }"#).expect("the config is written");
    GateConfig::apply_file(&path, &mut opts).expect_err("infinity is not a duration");
    assert_eq!(opts.freeze_min_secs, 1.00);
}

#[test]
fn loudness_tolerance_lu_rejects_a_value_that_overflows_to_infinity() {
    let mut opts = GateOptions::default();
    let dir = scratch("loudness_tolerance_lu_rejects_a_value_that_overflows_to_infinity");
    let path = dir.join("gate.json");
    std::fs::write(&path, r#"{ "loudness_tolerance_lu": -1e400 }"#).expect("the config is written");
    GateConfig::apply_file(&path, &mut opts).expect_err("negative infinity");
    assert_eq!(opts.loudness_tolerance_lu, 1.0);
}

#[test]
fn pop_warn_rejects_a_ratio_above_one() {
    // The ratio is `worst_step / peak_amplitude` and cannot exceed 1, so a
    // warning threshold above 1 is not lenient — it is a gate that cannot warn.
    let err = merge(r#"{ "pop_warn": 4.0 }"#).expect_err("a ratio above 1 cannot fire");
    assert!(err.to_string().contains("pop_warn"), "{err}");
    assert!(err.to_string().contains("between 0 and 1"), "{err}");
}

#[test]
fn pop_error_rejects_a_ratio_above_one() {
    let err = merge(r#"{ "pop_error": 4.0 }"#).expect_err("a ratio above 1 cannot fire");
    assert!(err.to_string().contains("pop_error"), "{err}");
}

#[test]
fn a_rejected_threshold_leaves_the_options_untouched() {
    let dir = scratch("gate_config_untouched");
    let path = dir.join("gate.json");
    std::fs::write(
        &path,
        r#"{ "pop_warn": 0.9, "pop_error": 0.2, "black_min_secs": 9.0 }"#,
    )
    .expect("the config is written");
    let mut opts = GateOptions::default();
    let err = GateConfig::apply_file(&path, &mut opts).expect_err("pop_error is below pop_warn");
    assert!(matches!(err, ConfigError::InvertedPop { .. }), "{err:?}");
    assert_eq!(
        opts.black_min_secs, 0.10,
        "a document that does not apply must not apply halfway"
    );
}

// ---------------------------------------------------------------------------
// The list the CLI quotes, and the list the gate reports
// ---------------------------------------------------------------------------

#[test]
fn the_key_list_the_cli_quotes_matches_the_struct() {
    // `FIELDS` is a hand-maintained list and an unused `pub const` in a library
    // never warns, so nothing else would say it had drifted from the struct.
    // Round-tripping a document that sets every field is the check: a field
    // added to the struct but not to `FIELDS` cannot be written here.
    let every = serde_json::json!({
        "pop_warn": 0.3,
        "pop_error": 0.5,
        "black_min_secs": 0.2,
        "freeze_min_secs": 2.0,
        "loudness_tolerance_lu": 1.5,
        "strict_captions": true,
        "run": ["loudness"],
    });
    let cfg = GateConfig::from_json("every.json", &every.to_string()).expect("every key is known");
    assert_eq!(cfg.pop_warn, Some(0.3));
    assert_eq!(cfg.pop_error, Some(0.5));
    assert_eq!(cfg.black_min_secs, Some(0.2));
    assert_eq!(cfg.freeze_min_secs, Some(2.0));
    assert_eq!(cfg.loudness_tolerance_lu, Some(1.5));
    assert_eq!(cfg.strict_captions, Some(true));
    assert_eq!(cfg.run, Some(vec!["loudness".to_string()]));
    assert_eq!(
        GateConfig::FIELDS.len(),
        7,
        "FIELDS lists every settable field; adding one means adding it there"
    );
}

#[test]
fn the_limits_in_force_are_reported_with_the_verdict() {
    let dir = scratch("gate_config_limits");
    let path = dir.join("gate.json");
    std::fs::write(
        &path,
        r#"{ "black_min_secs": 0.5, "strict_captions": true }"#,
    )
    .expect("the config is written");
    let mut opts = GateOptions::default();
    GateConfig::apply_file(&path, &mut opts).expect("a legal config");

    let limits = opts.limits();
    let json = serde_json::to_value(&limits).expect("limits serialise");
    assert_eq!(json["black_min_secs"], 0.5);
    assert_eq!(json["strict_captions"], true);
    assert_eq!(
        json["freeze_min_secs"], 1.0,
        "and the untouched ones say so"
    );
    assert_eq!(json["frame_origin"], 0);
    assert_eq!(
        json["run"].as_array().map(|a| a.len()),
        Some(film_gate::all_gates().len())
    );
}
