//! Loudness answers two questions, and says which one it is answering.
//!
//! `Profile::target_lufs` was declared on six profiles and read by nothing, so
//! `--profile` never moved the loudness verdict while the profile table
//! advertised a loudness expectation per platform. Reading it is only half the
//! fix: measured against the document's own target and measured against the
//! platform's target are different questions, and a single finding that names
//! one target while a reader assumes the other is the same defect as the dead
//! field, one layer up.
//!
//! | # | claim |
//! |---|---|
//! | 1 | a render that misses both targets produces two findings, with two different gate names |
//! | 2 | each finding states the target it measured against, in `limit` and in the message |
//! | 3 | a document miss is a render fault; a platform disagreement is a warning |
//! | 4 | a profile whose target equals the document's produces exactly one finding |
//! | 5 | the tolerance governs both findings |
//! | 6 | a file with no audio still reports "could not measure", not a pass |
//! | 7 | every fix names a command that exists |

mod support;

use film_gate::gates::loudness_gate;
use film_gate::{GateOptions, profile_by_name};
use film_ir::{Film, Frame, Severity};
use support::{fps24, make_tone, require_ffmpeg, scratch};

/// A film whose document asks for a level no profile here would ask for.
fn film(document_lufs: f64) -> Film {
    let mut f = Film::new("loud", fps24(), 64, 64);
    f.audio.integrated_lufs = document_lufs;
    f
}

fn profile_opts(name: &str) -> GateOptions {
    GateOptions {
        profile: *profile_by_name(name).expect("a named profile"),
        frame_origin: Frame(0),
        ..Default::default()
    }
}

fn gate(name: &str) -> Vec<film_gate::Finding> {
    let dir = scratch(&format!("loudness_{name}"));
    let file = make_tone(&dir, "tone.mkv");
    loudness_gate(&film(-20.0), &file, &profile_opts(name)).expect("loudness is measured")
}

#[test]
fn a_render_that_misses_both_targets_produces_two_findings() {
    let Some(_ffmpeg) = require_ffmpeg() else {
        return;
    };
    // -20 LUFS in the document; the `master` profile expects -23; a half-scale
    // sine measures about -9, so both deltas are far outside the 1 LU tolerance.
    let findings = gate("master");
    let gates: Vec<&str> = findings.iter().map(|f| f.gate.as_str()).collect();
    assert_eq!(
        gates,
        vec!["loudness", "loudness_platform"],
        "one finding per question, not one finding trying to answer both"
    );
}

#[test]
fn each_finding_states_the_target_it_measured_against() {
    let Some(_ffmpeg) = require_ffmpeg() else {
        return;
    };
    let findings = gate("master");
    let document = &findings[0];
    let platform = &findings[1];

    assert_eq!(
        document.limit,
        Some(-20.0),
        "the document finding compares against `audio.integrated_lufs`"
    );
    assert_eq!(
        platform.limit,
        Some(-23.0),
        "the platform finding compares against `Profile::target_lufs`"
    );
    assert!(
        document.message.contains("-20.0"),
        "and says so in words, not only in a number: {}",
        document.message
    );
    assert!(
        platform.message.contains("-23.0") && platform.message.contains("master"),
        "the platform finding names the profile as well as the target: {}",
        platform.message
    );
    assert_ne!(
        document.limit, platform.limit,
        "the two targets differ here; a report that could not tell them apart \
         would be indistinguishable from the single-finding version"
    );
}

#[test]
fn a_document_miss_is_a_render_fault_and_a_platform_disagreement_is_a_warning() {
    let Some(_ffmpeg) = require_ffmpeg() else {
        return;
    };
    let findings = gate("master");
    assert_eq!(
        findings[0].severity,
        Severity::Error,
        "the render did not hit what the film asks for; the delta is far past 3 LU"
    );
    assert_eq!(
        findings[1].severity,
        Severity::Warning,
        "a profile that disagrees with the document is a choice, not a fault"
    );
}

#[test]
fn a_profile_whose_target_equals_the_documents_adds_no_second_finding() {
    let Some(_ffmpeg) = require_ffmpeg() else {
        return;
    };
    // `youtube` is -14, and the document is set to -14 as well. There is no
    // second question to ask, so the platform finding must be absent rather
    // than restating the first one under a different name.
    let dir = scratch("loudness_agreeing_profile");
    let file = make_tone(&dir, "tone.mkv");
    let findings =
        loudness_gate(&film(-14.0), &file, &profile_opts("youtube")).expect("loudness is measured");
    assert_eq!(
        findings.len(),
        1,
        "one measurement, one finding: a second would say the same thing with a \
         different severity: {findings:#?}"
    );
    assert_eq!(findings[0].gate, "loudness");
    assert_eq!(findings[0].limit, Some(-14.0));
}

#[test]
fn a_profile_within_tolerance_of_the_document_adds_no_second_finding() {
    let Some(_ffmpeg) = require_ffmpeg() else {
        return;
    };
    let dir = scratch("loudness_near_profile");
    let file = make_tone(&dir, "tone.mkv");

    // `master` is -23. A document at -22 is one tolerance away, so the two
    // targets are the same question; a document at -20 is three away, so they
    // are genuinely different questions.
    let near =
        loudness_gate(&film(-22.0), &file, &profile_opts("master")).expect("loudness is measured");
    assert!(
        near.iter().all(|f| f.gate == "loudness"),
        "a platform target inside the tolerance of the document's asks nothing \
         new: {near:#?}"
    );

    let far =
        loudness_gate(&film(-20.0), &file, &profile_opts("master")).expect("loudness is measured");
    assert!(
        far.iter().any(|f| f.gate == "loudness_platform"),
        "and beyond it both questions get an answer: {far:#?}"
    );
}

#[test]
fn the_tolerance_governs_both_findings() {
    let Some(_ffmpeg) = require_ffmpeg() else {
        return;
    };
    let dir = scratch("loudness_tolerance");
    let file = make_tone(&dir, "tone.mkv");
    let findings = loudness_gate(
        &film(-20.0),
        &file,
        &GateOptions {
            loudness_tolerance_lu: 100.0,
            ..profile_opts("master")
        },
    )
    .expect("loudness is measured");
    assert!(
        findings.is_empty(),
        "a tolerance wide enough to cover both deltas silences both; the \
         platform check is not exempt from it"
    );
}

#[test]
fn a_file_with_no_audio_reports_that_it_could_not_measure() {
    let Some(_ffmpeg) = require_ffmpeg() else {
        return;
    };
    let dir = scratch("loudness_silent");
    let file = support::make_solid(&dir, "silent.mkv", 24, "black");
    let findings =
        loudness_gate(&film(-20.0), &file, &profile_opts("master")).expect("the probe runs");
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].gate, "loudness");
    assert!(
        findings[0].message.contains("could not measure"),
        "a gate that could not run says so; it does not report a pass, and it \
         does not report a disagreement it never measured: {}",
        findings[0].message
    );
}

#[test]
fn every_fix_names_a_command_that_exists() {
    let Some(_ffmpeg) = require_ffmpeg() else {
        return;
    };
    let findings = gate("master");

    // Checked against `crates/film-cli/src/cmd.rs` by hand:
    //   `film-lang audio set --lufs <n>`  -> `AudioCmd::Set { lufs }`
    //   `film-lang audio show`           -> `AudioCmd::Show`
    //   `--gate-config <path>`           -> `RunArgs` / `GateArgs`
    // There is no `--tolerance`, which is the flag this text used to name.
    for f in &findings {
        for token in f
            .fix
            .split_whitespace()
            .filter(|t| t.contains("film-lang") || t.starts_with("--"))
        {
            assert!(
                matches!(
                    token.trim_matches(['`', ',', '.', ';', ')', '(']),
                    "film-lang" | "--gate-config" | "--lufs" | "--profile"
                ),
                "`{token}` is not a command or flag this tool has: {}",
                f.fix
            );
        }
        assert!(
            !f.fix.contains("--tolerance"),
            "the flag this used to name does not exist: {}",
            f.fix
        );
    }
    assert!(
        findings[0].fix.contains("film-lang audio set"),
        "the document finding names the real way to state a target: {}",
        findings[0].fix
    );
    assert!(
        findings[1].fix.contains("film-lang audio set"),
        "and so does the platform finding: {}",
        findings[1].fix
    );
}
