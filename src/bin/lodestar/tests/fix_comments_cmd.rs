//! Comment-fix verb contracts: mechanical classes land with
//! receipts, `--check` writes nothing, human prose stays
//! byte-identical, and `--revert` restores pre-images. Hermetic:
//! tempdirs, spawned binary, no network, no model.

#[path = "common.rs"]
mod common;

use common::{run, stdout};
use std::path::{Path, PathBuf};

fn state(dir: &Path) -> PathBuf {
    dir.join("state")
}

fn fix_comments(dir: &Path, extra: &[&str]) -> serde_json::Value {
    let home = state(dir);
    let mut args = vec![
        "fix-comments".to_string(),
        "--root".to_string(),
        dir.to_string_lossy().into_owned(),
        "--state-dir".to_string(),
        home.to_string_lossy().into_owned(),
    ];
    args.extend(extra.iter().map(std::string::ToString::to_string));
    let owned: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = run(dir, &owned);
    assert!(out.status.success(), "fix-comments must exit 0: {out:?}");
    serde_json::from_str(&stdout(&out)).expect("fix-comments prints its JSON report")
}

#[test]
fn template_placeholders_regenerate_with_receipts() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("a.rs"),
        "/// TODO: add documentation\nfn load() {}\n",
    )
    .expect("write");
    let report = fix_comments(dir.path(), &[]);
    assert_eq!(
        report.get("fixed").expect("report"),
        &serde_json::json!(["a.rs"])
    );
    assert!(
        std::fs::read_to_string(dir.path().join("a.rs"))
            .expect("read back")
            .contains("Documents `load`.")
    );
    assert!(state(dir.path()).join("comment-journal.jsonl").is_file());
    assert!(state(dir.path()).join("comment-drafts.json").is_file());
}

#[test]
fn check_mode_reports_without_writing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let body = "/// TODO: add documentation\nfn load() {}\n";
    std::fs::write(dir.path().join("a.rs"), body).expect("write");
    let report = fix_comments(dir.path(), &["--check"]);
    assert_eq!(
        report.get("fixed").expect("report"),
        &serde_json::json!(["a.rs"])
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.rs")).expect("read back"),
        body
    );
    assert!(!state(dir.path()).join("comment-journal.jsonl").exists());
}

#[test]
fn proven_renames_propagate_and_revert_restores() {
    let dir = tempfile::tempdir().expect("tempdir");
    let body = "/// Calls `old` twice.\nfn run() {}\nfn new() {}\n";
    std::fs::write(dir.path().join("a.rs"), body).expect("write");
    let report = fix_comments(dir.path(), &["--rename", "old=new"]);
    assert_eq!(
        report.get("fixed").expect("report"),
        &serde_json::json!(["a.rs"])
    );
    assert!(
        std::fs::read_to_string(dir.path().join("a.rs"))
            .expect("read back")
            .contains("Calls `new` twice.")
    );
    let home = state(dir.path());
    let out = run(
        dir.path(),
        &[
            "fix-comments",
            "--root",
            &dir.path().to_string_lossy(),
            "--state-dir",
            &home.to_string_lossy(),
            "--revert",
        ],
    );
    assert!(out.status.success(), "revert must exit 0: {out:?}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.rs")).expect("read back"),
        body
    );
}

#[test]
fn human_prose_stays_byte_identical_with_drafts() {
    let dir = tempfile::tempdir().expect("tempdir");
    let body = "/// Calls `gone` twice.\nfn run() {}\n";
    std::fs::write(dir.path().join("a.rs"), body).expect("write");
    let report = fix_comments(dir.path(), &[]);
    assert_eq!(
        report.get("fixed").expect("report"),
        &serde_json::json!([]),
        "human prose never auto-edits"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.rs")).expect("read back"),
        body
    );
    let drafts = report.get("drafts").expect("drafts");
    assert!(
        drafts
            .as_array()
            .expect("array")
            .iter()
            .any(|draft| draft.get("symbol").and_then(|symbol| symbol.as_str()) == Some("run"))
    );
}

#[test]
fn malformed_rename_is_a_usage_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = state(dir.path());
    let out = run(
        dir.path(),
        &[
            "fix-comments",
            "--root",
            &dir.path().to_string_lossy(),
            "--state-dir",
            &home.to_string_lossy(),
            "--rename",
            "no-equals-here",
        ],
    );
    assert!(!out.status.success(), "malformed mapping must fail");
}
