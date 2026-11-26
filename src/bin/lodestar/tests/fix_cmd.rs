//! Fix-verb contracts: mechanical repairs land in place with a
//! journal row, `--check` writes nothing, a second run converges,
//! and `index` leaves badly-formatted bytes identical. Hermetic:
//! tempdirs, spawned binary, no network.

#[path = "common.rs"]
mod common;

use common::{run, stdout};
use std::path::{Path, PathBuf};

fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("main.rs"),
        "fn main() {\n    let x = 1;   \n}\n",
    )
    .expect("write");
    dir
}

fn state(dir: &Path) -> PathBuf {
    dir.join("state")
}

fn fix(dir: &Path, extra: &[&str]) -> serde_json::Value {
    let home = state(dir);
    let mut args = vec![
        "fix".to_string(),
        "--root".to_string(),
        dir.to_string_lossy().into_owned(),
        "--state-dir".to_string(),
        home.to_string_lossy().into_owned(),
    ];
    args.extend(extra.iter().map(std::string::ToString::to_string));
    let owned: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = run(dir, &owned);
    assert!(out.status.success(), "fix must exit 0: {out:?}");
    serde_json::from_str(&stdout(&out)).expect("fix prints its JSON report")
}

#[test]
fn fix_repairs_mechanical_issues_and_journals_them() {
    let dir = workspace();
    let report = fix(dir.path(), &[]);
    assert_eq!(
        report.get("fixed").expect("report"),
        &serde_json::json!(["main.rs"])
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("main.rs")).expect("read back"),
        "fn main() {\n    let x = 1;\n}\n"
    );
    assert!(state(dir.path()).join("fix-journal.jsonl").is_file());
}

#[test]
fn check_mode_reports_without_writing() {
    let dir = workspace();
    let before = std::fs::read_to_string(dir.path().join("main.rs")).expect("read");
    let report = fix(dir.path(), &["--check"]);
    assert_eq!(
        report.get("fixed").expect("report"),
        &serde_json::json!(["main.rs"])
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("main.rs")).expect("read back"),
        before
    );
    assert!(!state(dir.path()).join("fix-journal.jsonl").exists());
}

#[test]
fn second_run_converges_with_zero_edits() {
    let dir = workspace();
    fix(dir.path(), &[]);
    let report = fix(dir.path(), &[]);
    assert_eq!(report.get("fixed").expect("report"), &serde_json::json!([]));
    assert_eq!(
        report.get("converged").expect("report"),
        &serde_json::json!(true)
    );
}

#[test]
fn index_leaves_badly_formatted_bytes_identical() {
    let dir = workspace();
    let before = std::fs::read_to_string(dir.path().join("main.rs")).expect("read");
    let home = state(dir.path());
    let out = run(
        dir.path(),
        &["init", "--state-dir", &home.to_string_lossy()],
    );
    assert!(out.status.success(), "init must exit 0: {out:?}");
    let out = run(
        dir.path(),
        &[
            "index",
            "--root",
            &dir.path().to_string_lossy(),
            "--state-dir",
            &home.to_string_lossy(),
        ],
    );
    assert!(out.status.success(), "index must exit 0: {out:?}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("main.rs")).expect("read back"),
        before
    );
}
