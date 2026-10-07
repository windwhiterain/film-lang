//! The five fields this branch adds, and the five rules that refuse the mistakes.
//!
//! Every rule here needs a test that fails when the rule is removed, and the shape
//! of those tests is the same throughout: build the document that breaks exactly
//! one thing, and require the code *and* the `field` path. A validator rule with
//! no test is worse than no rule, because it reads as protection.
//!
//! | code | what it refuses |
//! |---|---|
//! | E034 | two video tracks sharing an `order` |
//! | E035 | an `opacity` outside `0..=1` |
//! | E036 | a grade knob set as both a value and a curve |
//! | E037 | a grade knob also set on a `color_adjust` filter |
//! | E038 | a constant temperature off the CIE daylight locus |
//! | E039 | a `pivot` on a clip with no scale and no rotation |
//!
//! # Where the expected sets come from
//!
//! The grade knob list and the pivot question are both read out of the generated
//! schema rather than typed here, for the reason `motion_curves.rs` gives: a list
//! written beside a type is a list that falls behind it, and a knob the list
//! forgot is a knob nothing validates.

mod support;

use film_ir::{BlendMode, Clip, Film, Grade, Knob, Pivot, Track, TrackKind};
use serde_json::{Value, json};
use support::{base_film, clip, clip_properties, field_of, issues_with_code};

/// A curve with two keys at the same frame: the one error that needs no knowledge
/// of what the property means, and E028's whole trigger.
fn bad_curve() -> Value {
    json!({
        "timebase": "timeline",
        "interp": "linear",
        "keys": [ { "at": 0, "value": 1.0 }, { "at": 0, "value": 2.0 } ],
    })
}

/// Every grade knob the schema admits, in schema order.
fn grade_knobs() -> Vec<String> {
    clip_properties()["grade"]["properties"]
        .as_object()
        .expect("grade is an object of knobs")
        .keys()
        .cloned()
        .collect()
}

fn film_with_grade(grade: Value) -> Film {
    let mut film = base_film();
    film.tracks[0].clips[0].grade = serde_json::from_value(grade).expect("a grade parses");
    film
}

// ===========================================================================
// Round trips
// ===========================================================================

/// The strongest form of "the field exists": write a document that names every
/// one of them, read it back, and require the value back. A field that does not
/// round-trip is a field an agent cannot write, whatever the schema says.
#[test]
fn every_new_field_survives_a_json_round_trip() {
    let curve = json!({
        "timebase": "timeline",
        "interp": "linear",
        "keys": [ { "at": 0, "value": 0.25 }, { "at": 24, "value": 0.75 } ],
    });
    let film = Film {
        tracks: vec![Track {
            id: "V1".into(),
            kind: TrackKind::Video,
            order: 3,
            muted: false,
            clips: vec![Clip {
                opacity: 0.25,
                blend: BlendMode::SoftLight,
                grade: Some(Grade {
                    exposure: Knob {
                        value: None,
                        curve: serde_json::from_value(curve.clone()).ok(),
                    },
                    temperature: Knob {
                        value: Some(4200.0),
                        curve: None,
                    },
                    ..Grade::default()
                }),
                pivot: Some(Pivot { x: 0.25, y: 0.75 }),
                ..clip("c1")
            }],
        }],
        ..base_film()
    };

    let json = film.to_json().expect("a document");
    let back = Film::from_json(&json).expect("and back again");
    assert_eq!(
        back, film,
        "a document naming every new field must read back equal"
    );

    // And each field is spelled the way the schema says it is, on the wire.
    let clip_json = &serde_json::from_str::<Value>(&json).expect("json")["tracks"][0]["clips"][0];
    assert_eq!(clip_json["opacity"], json!(0.25));
    assert_eq!(clip_json["blend"], json!("soft_light"));
    assert_eq!(clip_json["pivot"]["x"], json!(0.25));
    assert_eq!(clip_json["grade"]["temperature"]["value"], json!(4200.0));
    assert_eq!(
        clip_json["grade"]["exposure"]["curve"]["keys"][1]["at"],
        json!(24)
    );
    assert_eq!(
        serde_json::from_str::<Value>(&json).expect("json")["tracks"][0]["order"],
        json!(3)
    );
}

/// A clip that names nothing new writes none of it, so a diff of a film that has
/// not changed does not show five new keys on every clip.
#[test]
fn a_clip_naming_nothing_new_writes_nothing_new() {
    let json = base_film().to_json().expect("a document");
    for key in ["opacity", "blend", "grade", "pivot"] {
        assert!(
            !json.contains(&format!("\"{key}\"")),
            "`{key}` is at its neutral value and must not be written: {json}"
        );
    }
    // `order` is the exception, and deliberately: it is the z-order key, and a
    // track that does not state its own place in the stack is exactly the document
    // SPEC §4 says no longer counts. It defaults to 0 for a document written before
    // the field existed, and is written out from the first save onwards.
    assert!(
        json.contains("\"order\": 0"),
        "a track must always say what order it is in: {json}"
    );
}

/// The neutral values the IR publishes are the ones it uses.
#[test]
fn the_published_neutrals_are_the_neutrals() {
    let grade = Grade::default();
    assert!(
        grade.is_empty(),
        "an unnamed grade is empty, and says nothing"
    );
    assert!(
        grade.knobs().iter().all(|(_, k)| k.is_empty()),
        "no knob may be set by default"
    );
    let declared: Vec<(&str, f64)> = Grade::declared_neutrals();
    assert_eq!(
        declared.len(),
        grade_knobs().len(),
        "the type and the schema disagree about how many knobs there are"
    );
    for ((name, neutral), schema_name) in declared.iter().zip(grade_knobs()) {
        assert_eq!(*name, schema_name, "knob order must match the schema's");
        assert_eq!(
            *neutral,
            Grade::neutral(name),
            "the table must agree with itself"
        );
    }
    // An offset at zero, a slope or a power at one, a white balance at D65.
    assert_eq!(Grade::neutral("brightness"), 0.0);
    assert_eq!(Grade::neutral("exposure"), 0.0);
    assert_eq!(Grade::neutral("contrast"), 1.0);
    assert_eq!(Grade::neutral("saturation"), 1.0);
    assert_eq!(Grade::neutral("gamma"), 1.0);
    assert_eq!(Grade::neutral("temperature"), 6500.0);
}

/// The pivot's neutral is the centre, so a clip naming it and a clip not naming
/// it are the same picture — the property `Clip.speed` has, and the reason the
/// two spellings cannot drift apart.
#[test]
fn the_pivots_neutral_value_is_the_centre() {
    assert!(Pivot::CENTRE.is_centre());
    assert_eq!(
        Pivot { x: 0.5, y: 0.5 },
        Pivot::CENTRE,
        "a pivot written out in full must be the centre"
    );
    assert!(!Pivot { x: 0.0, y: 0.0 }.is_centre());
    // A centre of interest off the edge of the frame is legal, not a mistake, so
    // the validator has no range rule for it. This test exists so that stays a
    // decision rather than an omission.
    let mut film = base_film();
    film.tracks[0].clips[0].pivot = Some(Pivot { x: -2.0, y: 3.0 });
    film.tracks[0].clips[0]
        .filters
        .push(film_ir::Filter::Rotate { degrees: 15.0 });
    let report = film_ir::validate(&film);
    assert!(
        report.ok(),
        "a pivot with a rotation behind it is legal whatever its value: {}",
        report.render()
    );
}
/// Is the pivot curve-bearing? No, and this says so rather than leaving it to be
/// assumed.
///
/// It is a static point, so it does not appear in `Motion::curves` and cannot be
/// animated — which is a decision, not an oversight, and a test that states it is
/// what stops it from being read as an oversight later. Were it ever made
/// animatable it would have to be added to `curves()` at the same time, or the
/// validator would walk nothing and no issue could name it.
#[test]
fn the_pivot_is_not_an_animated_property() {
    let pivot_schema = &clip_properties()["pivot"];
    assert!(
        !support::is_curve(pivot_schema),
        "the pivot must not be a curve: {pivot_schema}"
    );
    // A point, not a curve: two numbers, and nothing that varies over the clip.
    let fields = pivot_schema["properties"]
        .as_object()
        .expect("a pivot has fields");
    let mut names: Vec<&str> = fields.keys().map(String::as_str).collect();
    names.sort();
    assert_eq!(names, vec!["x", "y"], "a pivot is a point, not a track");
    assert!(
        !film_ir::Motion::default()
            .curves()
            .iter()
            .any(|(name, _)| name.contains("pivot")),
        "a pivot is not one of a motion's curves"
    );
}

// ===========================================================================
// E034 — two video tracks claiming one order
// ===========================================================================

fn two_video_tracks(first: usize, second: usize) -> Film {
    let mut film = base_film();
    film.tracks.push(Track {
        id: "V2".into(),
        kind: TrackKind::Video,
        order: second,
        muted: false,
        clips: vec![clip("c2")],
    });
    film.tracks[0].order = first;
    film
}

#[test]
fn two_video_tracks_may_not_share_an_order() {
    let report = film_ir::validate(&two_video_tracks(2, 2));
    let e034 = issues_with_code(&report, "E034");
    assert_eq!(
        e034.len(),
        2,
        "both tracks must be told, not just the second one: {}",
        report.render()
    );
    let mut fields: Vec<&str> = e034.iter().filter_map(|i| i.field.as_deref()).collect();
    fields.sort();
    assert_eq!(
        fields,
        vec!["tracks[0].order", "tracks[1].order"],
        "each track must be pointed at by position"
    );
    for issue in &e034 {
        assert!(
            issue.suggestion.is_none(),
            "there is no one value that fixes this: the agent chooses which track moves"
        );
    }
}

#[test]
fn two_video_tracks_with_different_orders_are_fine() {
    let report = film_ir::validate(&two_video_tracks(0, 1));
    assert!(
        issues_with_code(&report, "E034").is_empty(),
        "distinct orders are the normal case: {}",
        report.render()
    );
}

/// The rule is about *video* tracks because only they have a z-order. An audio
/// track sharing a number is not ambiguous: beds are summed, so their order means
/// nothing, and refusing one would be refusing a document that does say what it
/// means.
#[test]
fn a_track_with_no_z_order_may_share_a_number() {
    let mut film = two_video_tracks(0, 1);
    film.tracks.push(Track {
        id: "A1".into(),
        kind: TrackKind::Audio,
        order: 1,
        muted: false,
        clips: vec![clip("a1")],
    });
    let report = film_ir::validate(&film);
    assert!(
        issues_with_code(&report, "E034").is_empty(),
        "an audio bed has no place in the z-order to be ambiguous about: {}",
        report.render()
    );
}

// ===========================================================================
// E035 — opacity
// ===========================================================================

#[test]
fn an_opacity_outside_the_unit_range_is_refused_with_a_value_that_fixes_it() {
    for (bad, want) in [(1.5, "1.0"), (-0.1, "0.0")] {
        let mut film = base_film();
        film.tracks[0].clips[0].opacity = bad;
        let report = film_ir::validate(&film);
        let issue = field_of(&report, "E035");
        assert_eq!(issue, "tracks[0].clips[0].opacity");
        assert_eq!(
            issues_with_code(&report, "E035")[0].suggestion.as_deref(),
            Some(want),
            "opacity {bad} must come back with the value that would satisfy the rule"
        );
    }
}

#[test]
fn the_edges_of_the_opacity_range_are_legal() {
    for good in [0.0, 0.5, 1.0] {
        let mut film = base_film();
        film.tracks[0].clips[0].opacity = good;
        let report = film_ir::validate(&film);
        assert!(
            issues_with_code(&report, "E035").is_empty(),
            "opacity {good} is a fraction: {}",
            report.render()
        );
    }
}

// ===========================================================================
// E036, E037, E038 — the grade knobs
// ===========================================================================

/// Every knob the schema admits must refuse a value *and* a curve, or a knob the
/// rule's list forgot is a knob the document can contradict with no complaint.
#[test]
fn every_knob_refuses_a_value_and_a_curve_together() {
    for knob in grade_knobs() {
        let grade = json!({ knob.clone(): { "value": 1.0, "curve": bad_curve() } });
        let report = film_ir::validate(&film_with_grade(grade));
        assert_eq!(
            issues_with_code(&report, "E036").len(),
            1,
            "knob `{knob}` set both ways must be refused: {}",
            report.render()
        );
        assert_eq!(
            field_of(&report, "E036"),
            format!("tracks[0].clips[0].grade.{knob}.value").as_str()
        );
    }
}

#[test]
fn a_knob_set_one_way_is_fine() {
    let good_curve = json!({
        "timebase": "timeline", "interp": "linear",
        "keys": [ { "at": 0, "value": 0.0 }, { "at": 12, "value": 1.0 } ],
    });
    for grade in [
        json!({ "exposure": { "value": 0.5 } }),
        json!({ "exposure": { "curve": good_curve } }),
    ] {
        let report = film_ir::validate(&film_with_grade(grade.clone()));
        assert!(
            issues_with_code(&report, "E036").is_empty(),
            "{grade} names the knob once and must be accepted: {}",
            report.render()
        );
    }
}

#[test]
fn a_knob_also_set_on_a_color_adjust_filter_is_refused() {
    for knob in ["brightness", "contrast", "saturation", "gamma"] {
        let mut film = film_with_grade(json!({ knob: { "value": 0.5 } }));
        film.tracks[0].clips[0].filters.push(
            film_ir::Filter::ColorAdjust {
                brightness: None,
                contrast: None,
                saturation: None,
                gamma: None,
            }
            .with(knob),
        );
        let report = film_ir::validate(&film);
        assert_eq!(
            issues_with_code(&report, "E037").len(),
            1,
            "`{knob}` named in both places must be refused: {}",
            report.render()
        );
        assert_eq!(
            field_of(&report, "E037"),
            format!("tracks[0].clips[0].grade.{knob}.value").as_str()
        );
    }
}

#[test]
fn a_knob_named_only_in_the_color_adjust_filter_is_fine() {
    // The pre-existing spelling must keep working, or the overlap rule is a
    // migration that nobody was told about.
    let mut film = base_film();
    film.tracks[0].clips[0]
        .filters
        .push(film_ir::Filter::ColorAdjust {
            brightness: Some(0.1),
            contrast: None,
            saturation: None,
            gamma: None,
        });
    let report = film_ir::validate(&film);
    assert!(
        report.ok(),
        "the old spelling is still the old spelling: {}",
        report.render()
    );
}

#[test]
fn a_constant_temperature_off_the_daylight_locus_is_refused() {
    for (bad, want) in [(550.0, "4000"), (9000.0, "7000")] {
        let report = film_ir::validate(&film_with_grade(json!({
            "temperature": { "value": bad }
        })));
        assert_eq!(
            issues_with_code(&report, "E038").len(),
            1,
            "temperature {bad}: {}",
            report.render()
        );
        let issue = issues_with_code(&report, "E038")[0];
        assert_eq!(
            issue.field.as_deref(),
            Some("tracks[0].clips[0].grade.temperature.value")
        );
        assert_eq!(issue.suggestion.as_deref(), Some(want));
    }
}

/// The asymmetry, stated as a test because it is the one that looks like an
/// oversight: a *curve* may leave the locus, a *constant* may not.
///
/// A curve is a trajectory, and its value at any frame is a consequence of where
/// its keys are — clamping is the only honest answer between two keys that sit
/// outside the locus, and it is what `daylight_locus` already does. A constant is
/// a choice, and `550` where `5500` was meant is a typo that clamping would turn
/// into a 4000 K white balance with exit code 0.
#[test]
fn a_curve_may_leave_the_daylight_locus_where_a_constant_may_not() {
    let report = film_ir::validate(&film_with_grade(json!({
        "temperature": { "curve": {
            "timebase": "timeline", "interp": "linear",
            "keys": [ { "at": 0, "value": 2500.0 }, { "at": 24, "value": 12000.0 } ],
        } }
    })));
    assert!(
        !issues_with_code(&report, "E038").is_empty() == false,
        "a curve that leaves the locus is clamped, not refused: {}",
        report.render()
    );
}

#[test]
fn a_grade_curve_is_validated_like_any_other_curve() {
    // The grade block's curves go through the same `check_curve` as a motion's,
    // and a knob the validator's list forgot would produce no issue at all.
    for knob in grade_knobs() {
        let report = film_ir::validate(&film_with_grade(
            json!({ knob.clone(): { "curve": bad_curve() } }),
        ));
        let issue = field_of(&report, "E028");
        assert_eq!(
            issue,
            format!("tracks[0].clips[0].grade.{knob}.curve.keys[1].at").as_str(),
            "the issue for a bad `{knob}` curve must name that knob"
        );
    }
}

// ===========================================================================
// E039 — a pivot with nothing to be the centre of
// ===========================================================================

#[test]
fn a_pivot_with_no_scale_and_no_rotation_is_refused() {
    let mut film = base_film();
    film.tracks[0].clips[0].pivot = Some(Pivot { x: 0.0, y: 0.0 });
    let report = film_ir::validate(&film);
    assert_eq!(
        issues_with_code(&report, "E039").len(),
        1,
        "{}",
        report.render()
    );
    assert_eq!(field_of(&report, "E039"), "tracks[0].clips[0].pivot");
}

#[test]
fn a_pan_or_a_crop_alone_does_not_make_a_pivot_mean_anything() {
    // Both move or reveal the picture without ever asking where its centre is, so
    // a pivot beside either is a field the renderer never reads. Tested per filter
    // because the rule is per filter, and a rule that quietly accepted one of them
    // would be a rule nobody could rely on.
    for filter in [
        film_ir::Filter::Crop {
            w: 32,
            h: 32,
            x: 0,
            y: 0,
        },
        film_ir::Filter::Motion(film_ir::Motion {
            x: Some(curve_x()),
            ..film_ir::Motion::default()
        }),
        film_ir::Filter::Motion(film_ir::Motion {
            crop: Some(film_ir::CropCurve {
                w: curve_w(),
                h: curve_h(),
                x: None,
                y: None,
            }),
            ..film_ir::Motion::default()
        }),
    ] {
        let mut film = base_film();
        film.tracks[0].clips[0].pivot = Some(Pivot { x: 0.25, y: 0.25 });
        film.tracks[0].clips[0].filters.push(filter);
        let report = film_ir::validate(&film);
        assert_eq!(
            issues_with_code(&report, "E039").len(),
            1,
            "{:?} does not read a pivot, so naming one is a no-op: {}",
            film.tracks[0].clips[0].filters,
            report.render()
        );
    }
}

#[test]
fn either_a_scale_or_a_rotation_makes_a_pivot_mean_something() {
    for filter in [
        film_ir::Filter::Scale { w: 32, h: 32 },
        film_ir::Filter::Rotate { degrees: 90.0 },
        film_ir::Filter::Motion(film_ir::Motion {
            scale: Some(curve_scale()),
            ..film_ir::Motion::default()
        }),
        film_ir::Filter::Motion(film_ir::Motion {
            rotate: Some(curve_rotate()),
            ..film_ir::Motion::default()
        }),
    ] {
        let mut film = base_film();
        film.tracks[0].clips[0].pivot = Some(Pivot { x: 0.25, y: 0.25 });
        film.tracks[0].clips[0].filters.push(filter.clone());
        let report = film_ir::validate(&film);
        assert!(
            issues_with_code(&report, "E039").is_empty(),
            "{filter:?} reads a pivot, so naming one is legal: {}",
            report.render()
        );
    }
}

// ===========================================================================
// small builders
// ===========================================================================

fn curve(at: i64, value: f64) -> film_ir::Curve {
    film_ir::Curve::new(
        film_ir::Timebase::Timeline,
        film_ir::Interp::Linear,
        vec![film_ir::KeyValue {
            at: film_ir::Frame(at),
            value,
        }],
    )
}

fn curve_x() -> film_ir::Curve {
    curve(0, 4.0)
}
fn curve_w() -> film_ir::Curve {
    curve(0, 32.0)
}
fn curve_h() -> film_ir::Curve {
    curve(0, 32.0)
}
fn curve_scale() -> film_ir::Curve {
    curve(0, 1.0)
}
fn curve_rotate() -> film_ir::Curve {
    curve(0, 0.0)
}

/// Set one field of a `ColorAdjust` filter and leave the rest alone.
///
/// Written as a method on the filter rather than as four near-identical literals
/// in the test, because the point of the test is *which* knob collides — and a
/// copy per knob is a copy that can fall behind the filter's own fields.
trait WithKnob {
    fn with(self, knob: &str) -> Self;
}

impl WithKnob for film_ir::Filter {
    fn with(self, knob: &str) -> Self {
        let value = Some(0.25);
        let (brightness, contrast, saturation, gamma) = match knob {
            "brightness" => (value, None, None, None),
            "contrast" => (None, value, None, None),
            "saturation" => (None, None, value, None),
            "gamma" => (None, None, None, value),
            other => panic!("no color_adjust field is named `{other}`"),
        };
        film_ir::Filter::ColorAdjust {
            brightness,
            contrast,
            saturation,
            gamma,
        }
    }
}
