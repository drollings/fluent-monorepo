//! Comment fix-loop goldens: mechanical classes auto-apply with
//! receipts, human prose yields drafts and stays byte-identical,
//! stale model rows never steer, and reverts restore pre-images.
//! Hermetic: tempdirs, hand-built scores, no network, no model.

use super::comment_fix::{
    CommentFixConfig, is_machine_placeholder, is_test_path, read_drafts, read_receipts,
    rename_doc_text, revert_comment_fix, run_comment_fix, template_stub,
};
use super::detectors::doc_hash;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn fixture(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    for (rel, body) in files {
        let path = dir.path().join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("mkdirs");
        }
        std::fs::write(&path, body).expect("write");
    }
    dir
}

fn state(dir: &Path) -> PathBuf {
    dir.join("state")
}

fn read(dir: &Path, rel: &str) -> String {
    std::fs::read_to_string(dir.join(rel)).expect("read back")
}

fn config() -> CommentFixConfig {
    CommentFixConfig {
        renames: BTreeMap::new(),
        ..CommentFixConfig::default_languages()
    }
}

fn with_renames(pairs: &[(&str, &str)]) -> CommentFixConfig {
    let mut base = config();
    for (old, new) in pairs {
        base.renames.insert((*old).to_string(), (*new).to_string());
    }
    base
}

/// Hand-built model tier: one hash-keyed row, no network.
fn seed_model_row(state_dir: &Path, file: &str, symbol: &str, doc: &str, verdict: &str) {
    std::fs::create_dir_all(state_dir).expect("mkdirs state");
    let conn = super::scores::open_scores(state_dir).expect("open scores");
    let closed = match verdict {
        "stale" => super::scoring::ClosedVerdict::Stale,
        "ok" => super::scoring::ClosedVerdict::Ok,
        _ => super::scoring::ClosedVerdict::Verbose,
    };
    super::scores::upsert_score(
        &conn,
        &super::scores::ScoreRecord {
            doc_hash: doc_hash(doc),
            file_path: file.to_string(),
            symbol_name: symbol.to_string(),
            source: super::scores::ScoreSource::Model,
            verdict: closed,
            confidence: Some(0.9),
            model: "test-model".to_string(),
            prompt_shape: 1,
            spans_json: "[]".to_string(),
            note: "seeded".to_string(),
            scored_at: 1_700_000_000,
        },
    )
    .expect("upsert");
}

#[test]
fn placeholders_are_machine_owned_and_prose_is_not() {
    assert!(is_machine_placeholder("TODO: add documentation"));
    assert!(is_machine_placeholder(
        "TODO: add documentation for this function"
    ));
    assert!(is_machine_placeholder("xxx"));
    assert!(is_machine_placeholder("Lorem ipsum dolor sit amet"));
    assert!(!is_machine_placeholder("TODO: revisit the cache layer"));
    assert!(!is_machine_placeholder("Calls `gone` twice."));
    assert!(!is_machine_placeholder(
        "TODO: add documentation. Also fix the cache leak below."
    ));
    assert!(!is_machine_placeholder("Loads the file."));
}

#[test]
fn generated_stubs_converge_without_firing_detectors() {
    let stub = template_stub("load");
    assert!(super::detectors::template_markers(&stub).is_empty());
    assert!(super::detectors::todo_markers(&stub).is_empty());
    assert!(
        super::detectors::dead_refs(&stub, &["load".to_string()].into_iter().collect()).is_empty()
    );
}

#[test]
fn rename_replaces_whole_words_only() {
    assert_eq!(
        rename_doc_text("Calls `old` then old_thing.", "old", "new"),
        Some("Calls `new` then old_thing.".to_string())
    );
    assert_eq!(rename_doc_text("Calls `gone` twice.", "old", "new"), None);
    assert_eq!(rename_doc_text("Calls `old`.", "old", "old"), None);
}

#[test]
fn test_paths_are_never_edit_candidates() {
    assert!(is_test_path("tests/a.rs"));
    assert!(is_test_path("src/tests/a.rs"));
    assert!(is_test_path("src/test_helper.rs"));
    assert!(is_test_path("src/a_test.rs"));
    assert!(!is_test_path("src/a.rs"));
    assert!(!is_test_path("src/latest.rs"));
}

#[test]
fn refusal_human_prose_untouched_by_construction() {
    let prose_dead = "/// Calls `gone` twice.\nfn run() {}\nfn gone_elsewhere() {}\n";
    let dir = fixture(&[("a.rs", prose_dead)]);
    let before = read(dir.path(), "a.rs");
    let report = run_comment_fix(dir.path(), &state(dir.path()), &config()).expect("runs");
    assert!(report.fixed.is_empty(), "human prose never auto-edits");
    assert_eq!(read(dir.path(), "a.rs"), before);
    assert!(read_receipts(&state(dir.path())).is_empty());
    assert!(
        report.drafts.iter().any(|draft| draft.symbol == "run"),
        "unproven dead ref escalates as a draft: {:?}",
        report.drafts
    );
}

#[test]
fn template_placeholder_regenerates_stub_with_receipt() {
    let body = "/// TODO: add documentation\nfn load() {}\n";
    let dir = fixture(&[("a.rs", body)]);
    let report = run_comment_fix(dir.path(), &state(dir.path()), &config()).expect("runs");
    assert_eq!(report.fixed, vec!["a.rs".to_string()]);
    let after = read(dir.path(), "a.rs");
    assert!(
        after.contains(&template_stub("load")),
        "stub lands:\n{after}"
    );
    assert!(!after.contains("TODO"), "placeholder gone:\n{after}");
    let receipts = read_receipts(&state(dir.path()));
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0].symbol, "load");
    assert_eq!(receipts[0].class, "template");
    assert_ne!(receipts[0].pre_hash, receipts[0].post_hash);
    // Second run converges: the stub fires no detector.
    let second = run_comment_fix(dir.path(), &state(dir.path()), &config()).expect("rerun");
    assert!(second.fixed.is_empty());
    assert!(second.converged);
}

#[test]
fn human_todo_stays_a_draft_not_an_edit() {
    let body = "/// TODO: revisit the cache layer\nfn run() {}\n";
    let dir = fixture(&[("a.rs", body)]);
    let before = read(dir.path(), "a.rs");
    seed_model_row(
        &state(dir.path()),
        "a.rs",
        "run",
        "TODO: revisit the cache layer",
        "stale",
    );
    let report = run_comment_fix(dir.path(), &state(dir.path()), &config()).expect("runs");
    assert!(report.fixed.is_empty());
    assert_eq!(read(dir.path(), "a.rs"), before);
    assert!(report.drafts.iter().any(|draft| draft.symbol == "run"));
}

#[test]
fn rename_propagates_proven_mapping_with_receipt() {
    let body = "/// Calls `old` then `old` again.\nfn run() {}\nfn new() {}\n";
    let dir = fixture(&[("a.rs", body)]);
    let report = run_comment_fix(
        dir.path(),
        &state(dir.path()),
        &with_renames(&[("old", "new")]),
    )
    .expect("runs");
    assert_eq!(report.fixed, vec!["a.rs".to_string()]);
    let after = read(dir.path(), "a.rs");
    assert!(
        after.contains("Calls `new` then `new` again."),
        "renamed:\n{after}"
    );
    assert!(!after.contains("`old`"), "old token gone:\n{after}");
    let receipts = read_receipts(&state(dir.path()));
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0].class, "rename");
    let second = run_comment_fix(
        dir.path(),
        &state(dir.path()),
        &with_renames(&[("old", "new")]),
    )
    .expect("rerun");
    assert!(second.fixed.is_empty(), "renamed doc converges");
}

#[test]
fn rename_without_proof_yields_draft_not_edit() {
    let body = "/// Calls `old` twice.\nfn run() {}\nfn new() {}\n";
    let dir = fixture(&[("a.rs", body)]);
    let before = read(dir.path(), "a.rs");
    let report = run_comment_fix(dir.path(), &state(dir.path()), &config()).expect("runs");
    assert!(report.fixed.is_empty());
    assert_eq!(read(dir.path(), "a.rs"), before);
    assert!(report.drafts.iter().any(|draft| draft.symbol == "run"));
}

#[test]
fn model_ok_against_rule_fire_yields_draft() {
    let body = "/// TODO: add documentation\nfn load() {}\n";
    let dir = fixture(&[("a.rs", body)]);
    std::fs::create_dir_all(state(dir.path())).expect("mkdirs");
    seed_model_row(
        &state(dir.path()),
        "a.rs",
        "load",
        "TODO: add documentation",
        "ok",
    );
    let before = read(dir.path(), "a.rs");
    let report = run_comment_fix(
        dir.path(),
        &state(dir.path()),
        &CommentFixConfig {
            model: Some("test-model".to_string()),
            ..config()
        },
    )
    .expect("runs");
    assert!(
        report.fixed.is_empty(),
        "conflicting tiers never auto-apply"
    );
    assert_eq!(read(dir.path(), "a.rs"), before);
    assert!(report.drafts.iter().any(|draft| draft.symbol == "load"));
}

#[test]
fn stale_model_hash_is_ignored_before_acting() {
    let body = "/// TODO: add documentation\nfn load() {}\n";
    let dir = fixture(&[("a.rs", body)]);
    std::fs::create_dir_all(state(dir.path())).expect("mkdirs");
    seed_model_row(
        &state(dir.path()),
        "a.rs",
        "load",
        "some other doc text",
        "ok",
    );
    let report = run_comment_fix(
        dir.path(),
        &state(dir.path()),
        &CommentFixConfig {
            model: Some("test-model".to_string()),
            ..config()
        },
    )
    .expect("runs");
    assert_eq!(
        report.fixed,
        vec!["a.rs".to_string()],
        "rule tier acts alone"
    );
    assert!(read_receipts(&state(dir.path()))[0].model_verdict.is_none());
}

#[test]
fn model_stale_without_live_rule_yields_draft() {
    let body = "/// Loads the file from disk.\nfn load() {}\n";
    let dir = fixture(&[("a.rs", body)]);
    std::fs::create_dir_all(state(dir.path())).expect("mkdirs");
    seed_model_row(
        &state(dir.path()),
        "a.rs",
        "load",
        "Loads the file from disk.",
        "stale",
    );
    let before = read(dir.path(), "a.rs");
    let report = run_comment_fix(dir.path(), &state(dir.path()), &config()).expect("runs");
    assert!(
        report.fixed.is_empty(),
        "no live corroboration, no auto-apply"
    );
    assert_eq!(read(dir.path(), "a.rs"), before);
    assert!(report.drafts.iter().any(|draft| draft.symbol == "load"));
}

#[test]
fn check_mode_reports_without_writing_anything() {
    let body = "/// TODO: add documentation\nfn load() {}\n";
    let dir = fixture(&[("a.rs", body)]);
    let probing = CommentFixConfig {
        dry_run: true,
        ..config()
    };
    let report = run_comment_fix(dir.path(), &state(dir.path()), &probing).expect("runs");
    assert_eq!(report.fixed, vec!["a.rs".to_string()]);
    assert_eq!(read(dir.path(), "a.rs"), body);
    assert!(!state(dir.path()).join("comment-journal.jsonl").exists());
    assert!(!state(dir.path()).join("comment-drafts.json").exists());
}

#[test]
fn revert_restores_pre_image_and_journals_revert() {
    let body = "/// TODO: add documentation\nfn load() {}\n";
    let dir = fixture(&[("a.rs", body)]);
    run_comment_fix(dir.path(), &state(dir.path()), &config()).expect("apply");
    assert_ne!(read(dir.path(), "a.rs"), body);
    let reverted = revert_comment_fix(dir.path(), &state(dir.path())).expect("revert");
    assert_eq!(reverted.reverted, vec!["a.rs".to_string()]);
    assert_eq!(read(dir.path(), "a.rs"), body);
    assert!(
        read_receipts(&state(dir.path()))
            .iter()
            .any(|row| row.class == "comment-revert"),
        "revert itself is journaled"
    );
    let again = revert_comment_fix(dir.path(), &state(dir.path())).expect("second revert");
    assert!(again.reverted.is_empty(), "revert converges");
    assert_eq!(read(dir.path(), "a.rs"), body);
}

#[test]
fn revert_after_human_edit_skips_with_warning() {
    let body = "/// TODO: add documentation\nfn load() {}\n";
    let dir = fixture(&[("a.rs", body)]);
    run_comment_fix(dir.path(), &state(dir.path()), &config()).expect("apply");
    std::fs::write(
        dir.path().join("a.rs"),
        "/// Human rewrote this.\nfn load() {}\n",
    )
    .expect("human edit");
    let reverted = revert_comment_fix(dir.path(), &state(dir.path())).expect("revert");
    assert!(reverted.reverted.is_empty());
    assert!(
        !reverted.warnings.is_empty(),
        "human edit is reported, never clobbered"
    );
    assert_eq!(
        read(dir.path(), "a.rs"),
        "/// Human rewrote this.\nfn load() {}\n"
    );
}

#[test]
fn test_paths_never_edited_even_for_placeholders() {
    let body = "/// TODO: add documentation\nfn load() {}\n";
    let dir = fixture(&[("tests/a.rs", body)]);
    let report = run_comment_fix(dir.path(), &state(dir.path()), &config()).expect("runs");
    assert!(report.fixed.is_empty());
    assert_eq!(read(dir.path(), "tests/a.rs"), body);
}

#[test]
fn docstring_style_defers_to_drafts() {
    let body = "def load():\n    \"\"\"TODO: add documentation\"\"\"\n    pass\n";
    let dir = fixture(&[("b.py", body)]);
    let report = run_comment_fix(dir.path(), &state(dir.path()), &config()).expect("runs");
    assert!(
        report.fixed.is_empty(),
        "docstring surgery ships separately"
    );
    assert_eq!(read(dir.path(), "b.py"), body);
    assert!(report.drafts.iter().any(|draft| draft.symbol == "load"));
}

#[test]
fn drafts_file_is_deterministic_and_sorted() {
    let dir = fixture(&[
        ("b.rs", "/// Calls `gone_b`.\nfn bee() {}\n"),
        ("a.rs", "/// Calls `gone_a`.\nfn aye() {}\n"),
    ]);
    let report = run_comment_fix(dir.path(), &state(dir.path()), &config()).expect("runs");
    assert!(report.fixed.is_empty());
    let stored = read_drafts(&state(dir.path()));
    let files: Vec<&str> = stored.iter().map(|draft| draft.file.as_str()).collect();
    assert_eq!(files, vec!["a.rs", "b.rs"]);
    assert_eq!(stored, read_drafts(&state(dir.path())), "stable reread");
}
