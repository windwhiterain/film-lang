//! A document this repo's own tooling writes must be readable by it.
//!
//! # The defect this file exists for
//!
//! A UTF-8 byte-order mark is what PowerShell's `Set-Content -Encoding UTF8`,
//! `.NET`'s `File.WriteAllText` and several editors put in front of a file
//! without being asked. `serde_json` reports one as
//!
//! ```text
//! expected value at line 1 column 1
//! ```
//!
//! which names neither the cause nor the fix, so the reader is sent to look for
//! a syntax error in a document that has none. `film-gate`'s config reader was
//! taught to strip it; the **IR** loader was not, which meant the file that
//! starts every single command — `run`, `check`, `show`, `asset`, `clip`,
//! `look` — could not be read at all on the platform this repo is developed on.
//!
//! Stripping three bytes is the whole fix, and the whole risk is *how many*
//! bytes get stripped. A reader that also trimmed whitespace would let a
//! genuinely malformed document start passing for a reason nobody can trace, so
//! claims 4 and 5 pin exactly where the leniency stops.
//!
//! | # | claim |
//! |---|---|
//! | 1 | a BOM'd film document loads, and every command that starts by reading one works |
//! | 2 | a BOM'd patch document applies |
//! | 3 | two BOM'd film documents compare |
//! | 4 | a document malformed for some *other* reason is still rejected |
//! | 5 | a BOM that is not the very first thing in the file is **not** stripped |
//! | 6 | a document with no BOM behaves exactly as it did before |
//! | 7 | a BOM'd gate config is read by the gate that owns that reader too |

mod support;

use support::{document_of, json_of, minimal_film, run, scratch, text_of, with_bom, write_bytes};

/// The three commands between them cover both IR readers: `show` goes through
/// `project::load`, and `check` / `run` go through `load_strict`.
#[test]
fn a_film_document_with_a_bom_loads() {
    let dir = scratch("bom_loads");
    let path = dir.join("project.film");
    write_bytes(&path, &with_bom(&document_of(&minimal_film())));

    for args in [
        vec!["--path", path.to_str().unwrap(), "show"],
        vec!["--path", path.to_str().unwrap(), "check"],
        vec!["--path", path.to_str().unwrap(), "run", "--plan-only"],
    ] {
        let out = run(&args);
        assert!(
            out.status.success(),
            "`{}` rejected a BOM'd document:\n{}",
            args[2],
            text_of(&out)
        );
    }
}

/// A patch is a second document the user writes, read by a different call site
/// with its own error message — so it can drift from the IR reader, and did.
#[test]
fn a_patch_document_with_a_bom_is_applied() {
    let dir = scratch("bom_patch");
    let ir = dir.join("project.film");
    let patch = dir.join("patch.json");
    write_bytes(&ir, &with_bom(&document_of(&minimal_film())));
    write_bytes(&patch, &with_bom(r#"{"meta": {"name": "renamed"}}"#));

    let out = run(&[
        "--path",
        ir.to_str().unwrap(),
        "patch",
        patch.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "a BOM'd patch was rejected:\n{}",
        text_of(&out)
    );
    assert_eq!(
        json_of(&out)["applied"],
        serde_json::json!(["meta"]),
        "the patch must actually have been merged, not merely parsed"
    );
}

/// `diff` has its own two reads, one per argument, and neither of them is the
/// loader the other commands use.
#[test]
fn two_film_documents_with_a_bom_compare() {
    let dir = scratch("bom_diff");
    let a = dir.join("a.film");
    let b = dir.join("b.film");
    let base = minimal_film();

    let mut other = base.clone();
    other.meta.name = "other".into();
    write_bytes(&a, &with_bom(&document_of(&base)));
    write_bytes(&b, &with_bom(&document_of(&other)));

    let out = run(&["diff", a.to_str().unwrap(), b.to_str().unwrap()]);
    assert!(
        out.status.success(),
        "a BOM'd document was rejected:\n{}",
        text_of(&out)
    );
}

/// The leniency is three bytes, not a general tidying-up. A document that is
/// broken for an unrelated reason has to keep failing.
#[test]
fn a_document_malformed_for_another_reason_is_still_rejected() {
    let dir = scratch("bom_still_rejects");
    let path = dir.join("project.film");
    write_bytes(&path, &with_bom(r#"{ "schema_version": "film-lang/1", "#));

    let out = run(&["--path", path.to_str().unwrap(), "show"]);
    assert!(
        !out.status.success(),
        "a truncated document was accepted:\n{}",
        text_of(&out)
    );
    assert!(
        text_of(&out).contains("is not a valid film document"),
        "the error should name the document and its problem:\n{}",
        text_of(&out)
    );
}

/// The sharp edge of "strip a leading BOM": exactly one BOM, and only when it
/// is the first thing in the file. A BOM behind a space is a malformed
/// document, and trimming the space to reach it would make a file load for a
/// reason no reader of this code could reconstruct.
#[test]
fn a_bom_that_is_not_the_first_byte_is_not_stripped() {
    let dir = scratch("bom_not_leading");
    let path = dir.join("project.film");
    let mut document = b" ".to_vec();
    document.extend(with_bom(&document_of(&minimal_film())));
    write_bytes(&path, &document);

    let out = run(&["--path", path.to_str().unwrap(), "show"]);
    assert!(
        !out.status.success(),
        "a BOM behind a space was accepted; the reader is tidying up more than \
         the one case that was asked for:\n{}",
        text_of(&out)
    );
}

/// No BOM means no change, byte for byte: leading and trailing whitespace are
/// still passed through to the parser untouched, and the payload that comes
/// back is the same document.
///
/// The comparison is against the same document written without the whitespace,
/// not against a recorded string, so this fails if the reader ever starts
/// trimming.
#[test]
fn a_document_without_a_bom_behaves_exactly_as_before() {
    let dir = scratch("bom_untouched");
    let plain = dir.join("plain.film");
    let padded = dir.join("padded.film");
    let document = document_of(&minimal_film());

    write_bytes(&plain, document.as_bytes());
    write_bytes(&padded, format!("\n  \n{document}\n\n").as_bytes());

    let from_plain = run(&["--path", plain.to_str().unwrap(), "show"]);
    let from_padded = run(&["--path", padded.to_str().unwrap(), "show"]);
    assert!(
        from_plain.status.success(),
        "plain:\n{}",
        text_of(&from_plain)
    );
    assert!(
        from_padded.status.success(),
        "padded:\n{}",
        text_of(&from_padded)
    );

    assert_eq!(
        json_of(&from_plain),
        json_of(&from_padded),
        "whitespace around a document must not reach the parsed film"
    );
}

/// The gate config is read by `film-gate`, not by this crate, and it already
/// strips the mark. Pinned from the CLI because the failure it prevents is the
/// worst of the set: `run` gates every render, so a config that will not parse
/// stops the primary loop rather than one subcommand.
#[test]
fn a_gate_config_with_a_bom_is_read() {
    let dir = scratch("bom_gate_config");
    let ir = dir.join("project.film");
    let config = dir.join("gate.json");
    write_bytes(&ir, &with_bom(&document_of(&minimal_film())));
    // An unknown key: the file parses, then fails on its contents. If the BOM
    // were not stripped the message would be a JSON parse error instead, which
    // is what this asserts the absence of.
    write_bytes(&config, &with_bom(r#"{ "not_a_gate_key": 1 }"#));

    let out = run(&[
        "--path",
        ir.to_str().unwrap(),
        "gate",
        "--gate-config",
        config.to_str().unwrap(),
    ]);
    let text = text_of(&out);
    assert!(
        text.contains("not_a_gate_key"),
        "the config should have been read and rejected for its contents:\n{text}"
    );
    assert!(
        !text.contains("expected value at line 1 column 1"),
        "the BOM was not stripped before parsing:\n{text}"
    );
}
