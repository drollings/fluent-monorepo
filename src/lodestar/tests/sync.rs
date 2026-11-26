//! Change-gating, generation-guard, and loud-failure tests: fresh-tree
//! init, hostile-state refusal, unconfigured warnings, empty-selection
//! failure, stat+hash gating, purge, eval exclusion, receipts, and
//! concurrent-sync safety. Hermetic: tempdirs, no network, no model.

use super::sync::{
    decide, is_eval_excluded, run_sync, run_sync_with, select, SyncConfig, SyncError,
    MANIFEST_FILE, RECEIPTS_FILE, SCHEMA_VERSION,
};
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

fn runtime() -> std::sync::Arc<dyn fluent_wvr::WvrRuntime> {
    fluent_concurrency::tokio_runtime()
}

fn caps() -> fluent_wvr::CapabilitySet {
    fluent_wvr::CapabilitySet::new()
}

fn state(dir: &Path) -> PathBuf {
    dir.join("state")
}

async fn sync(dir: &Path) -> super::sync::SyncReport {
    run_sync(dir, &state(dir), runtime(), &caps())
        .await
        .expect("sync runs clean on fixtures")
}

#[test]
fn eval_paths_are_excluded_at_selection() {
    assert!(is_eval_excluded("doc/guidance/eval/a.rs"));
    assert!(is_eval_excluded("src/guidance/corpora/a.rs"));
    assert!(!is_eval_excluded("src/main.rs"));
}

#[test]
fn decide_splits_unchanged_stale_and_deleted() {
    let prior: BTreeMap<String, super::sync::FileState> = [
        (
            "same.rs".to_string(),
            super::sync::FileState {
                size_bytes: 3,
                mtime_ns: 7,
                hash: "h".to_string(),
            },
        ),
        (
            "touch.rs".to_string(),
            super::sync::FileState {
                size_bytes: 3,
                mtime_ns: 7,
                hash: "h".to_string(),
            },
        ),
        (
            "gone.rs".to_string(),
            super::sync::FileState {
                size_bytes: 1,
                mtime_ns: 1,
                hash: "g".to_string(),
            },
        ),
    ]
    .into_iter()
    .collect();
    let seen = vec![
        ("same.rs".to_string(), 3, 7),
        ("touch.rs".to_string(), 4, 9),
    ];
    let decision = decide(&prior, &seen);
    assert_eq!(decision.unchanged, vec!["same.rs".to_string()]);
    assert_eq!(decision.stale, vec!["touch.rs".to_string()]);
    assert_eq!(decision.deleted, vec!["gone.rs".to_string()]);
}

#[tokio::test]
async fn fresh_tree_sync_creates_everything() {
    let dir = fixture(&[("a.rs", "pub fn alpha() {}\n")]);
    let report = sync(dir.path()).await;
    assert_eq!(report.files_seen, 1);
    assert_eq!(report.changed, 1);
    assert!(report.warnings.is_empty());
    let home = state(dir.path());
    assert!(home.join("generation.json").is_file());
    assert!(home.join("files.json").is_file());
    assert!(home.join(RECEIPTS_FILE).is_file());
    let text = std::fs::read_to_string(home.join(MANIFEST_FILE)).expect("manifest");
    assert_eq!(text.lines().count(), 1);
}

#[tokio::test]
async fn resync_without_changes_reprocesses_nothing() {
    let dir = fixture(&[("a.rs", "pub fn alpha() {}\n")]);
    sync(dir.path()).await;
    let before = std::fs::read_to_string(state(dir.path()).join(MANIFEST_FILE)).expect("manifest");
    let report = sync(dir.path()).await;
    assert_eq!(report.unchanged, 1);
    assert_eq!(report.changed, 0);
    assert_eq!(report.deleted, 0);
    let after = std::fs::read_to_string(state(dir.path()).join(MANIFEST_FILE)).expect("manifest");
    assert_eq!(before, after, "converged pass rewrites nothing");
}

#[tokio::test]
async fn edited_file_reparses_and_deleted_file_purges() {
    let dir = fixture(&[
        ("a.rs", "pub fn alpha() {}\n"),
        ("b.rs", "pub fn beta() {}\n"),
    ]);
    sync(dir.path()).await;
    std::fs::write(dir.path().join("a.rs"), "pub fn alpha2() {}\n").expect("edit");
    std::fs::remove_file(dir.path().join("b.rs")).expect("delete");
    let report = sync(dir.path()).await;
    assert_eq!(report.changed, 1);
    assert_eq!(report.deleted, 1);
    let text = std::fs::read_to_string(state(dir.path()).join(MANIFEST_FILE)).expect("manifest");
    let paths: Vec<String> = text
        .lines()
        .map(|line| {
            serde_json::from_str::<serde_json::Value>(line).expect("row")["path"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(paths, vec!["a.rs".to_string()]);
    let names: Vec<String> = std::fs::read_to_string(state(dir.path()).join(RECEIPTS_FILE))
        .expect("receipts")
        .lines()
        .map(|line| {
            serde_json::from_str::<serde_json::Value>(line).expect("row")["name"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(names, vec!["alpha2".to_string()]);
}

#[tokio::test]
async fn hostile_state_refuses_with_file_list() {
    let dir = fixture(&[("a.rs", "pub fn alpha() {}\n")]);
    let home = state(dir.path());
    std::fs::create_dir_all(&home).expect("mkdirs");
    std::fs::write(home.join("generation.json"), r#"{"version":999}"#).expect("write");
    std::fs::write(home.join("stray.json"), "{}").expect("write");
    let err = run_sync(dir.path(), &home, runtime(), &caps())
        .await
        .expect_err("version mismatch must refuse");
    let msg = err.to_string();
    assert!(msg.contains("generation.json"), "names the marker: {msg}");
    assert!(msg.contains("stray.json"), "lists the state files: {msg}");
    assert!(
        matches!(err, SyncError::MarkerMismatch { .. }),
        "typed refusal, got {err:?}"
    );
}

#[tokio::test]
async fn corrupt_marker_refuses_like_a_mismatch() {
    let dir = fixture(&[("a.rs", "pub fn alpha() {}\n")]);
    let home = state(dir.path());
    std::fs::create_dir_all(&home).expect("mkdirs");
    std::fs::write(home.join("generation.json"), "not json").expect("write");
    let err = run_sync(dir.path(), &home, runtime(), &caps())
        .await
        .expect_err("corrupt marker must refuse");
    assert!(
        matches!(err, SyncError::MarkerMismatch { .. }),
        "got {err:?}"
    );
}

#[tokio::test]
async fn marker_matches_current_schema_after_init() {
    let dir = fixture(&[("a.rs", "pub fn alpha() {}\n")]);
    sync(dir.path()).await;
    let text = std::fs::read_to_string(state(dir.path()).join("generation.json")).expect("marker");
    let marker: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert_eq!(marker["version"], SCHEMA_VERSION);
}

#[tokio::test]
async fn unconfigured_extensions_warn_instead_of_silently_indexing_nothing() {
    let dir = fixture(&[("a.rs", "pub fn alpha() {}\n")]);
    let config = SyncConfig {
        extensions: Vec::new(),
    };
    let report = run_sync_with(dir.path(), &state(dir.path()), &config, runtime(), &caps())
        .await
        .expect("unconfigured sync warns, never fails");
    assert_eq!(report.files_seen, 0);
    assert!(!report.warnings.is_empty(), "loud warning required");
}

#[test]
fn empty_extensions_warn_at_selection() {
    let dir = fixture(&[("a.rs", "pub fn alpha() {}\n")]);
    let selection = select(dir.path(), &[]).expect("selection warns");
    assert!(selection.files.is_empty());
    assert!(!selection.warnings.is_empty());
}

#[tokio::test]
#[cfg_attr(not(unix), ignore)]
async fn sync_indexes_around_symlinks() {
    let outside = tempfile::tempdir().expect("tempdir");
    let secret = outside.path().join("secret.txt");
    std::fs::write(&secret, "classified bytes\n").expect("write");
    let dir = fixture(&[("live.rs", "fn live() {}\n")]);
    std::os::unix::fs::symlink(&secret, dir.path().join("evil.rs")).expect("link");
    let report = run_sync(dir.path(), &state(dir.path()), runtime(), &caps())
        .await
        .expect("sync proceeds around the skip");
    assert_eq!(report.files_seen, 1, "real files still sync");
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("evil.rs")),
        "skip stays loud on the report: {:?}",
        report.warnings
    );
    let manifest =
        std::fs::read_to_string(state(dir.path()).join(MANIFEST_FILE)).expect("manifest");
    assert!(!manifest.contains("evil.rs"), "link never recorded");
    assert!(manifest.contains("live.rs"), "real file recorded");
}

#[test]
#[cfg_attr(not(unix), ignore)]
fn symlinked_files_are_skipped_loudly() {
    let outside = tempfile::tempdir().expect("tempdir");
    let secret = outside.path().join("secret.txt");
    std::fs::write(&secret, "classified bytes\n").expect("write");
    let dir = fixture(&[("live.rs", "fn live() {}\n")]);
    std::os::unix::fs::symlink(&secret, dir.path().join("evil.rs")).expect("link");
    let selection = select(dir.path(), &["rs".to_string()]).expect("selection");
    assert!(
        selection
            .files
            .iter()
            .all(|file| file.relative != "evil.rs"),
        "symlinks never enter the index"
    );
    assert!(
        selection
            .files
            .iter()
            .any(|file| file.relative == "live.rs"),
        "real files still selected"
    );
    assert!(
        selection
            .warnings
            .iter()
            .any(|warning| warning.contains("evil.rs")),
        "skip is loud, never silent: {:?}",
        selection.warnings
    );
}

#[tokio::test]
async fn empty_selection_with_files_present_fails_loudly() {
    let dir = fixture(&[("doc/guidance/eval/a.rs", "pub fn alpha() {}\n")]);
    let err = run_sync(dir.path(), &state(dir.path()), runtime(), &caps())
        .await
        .expect_err("excluded-everything must fail, never clean");
    assert!(
        matches!(err, SyncError::EmptySelection { .. }),
        "typed failure, got {err:?}"
    );
    assert!(err.to_string().contains("doc/guidance/eval"));
}

#[tokio::test]
async fn eval_corpus_excluded_but_rest_selected() {
    let dir = fixture(&[
        ("doc/guidance/eval/a.rs", "pub fn alpha() {}\n"),
        ("src/b.rs", "pub fn beta() {}\n"),
    ]);
    let report = run_sync(dir.path(), &state(dir.path()), runtime(), &caps())
        .await
        .expect("partial exclusion still syncs");
    assert_eq!(report.files_seen, 1);
    let text = std::fs::read_to_string(state(dir.path()).join(MANIFEST_FILE)).expect("manifest");
    assert!(text.contains("src/b.rs"));
    assert!(!text.contains("doc/guidance/eval"));
}

#[tokio::test]
async fn receipts_carry_interface_hashes_and_deferred_doc_hashes() {
    let dir = fixture(&[("a.rs", "pub fn alpha() {}\n")]);
    sync(dir.path()).await;
    let text = std::fs::read_to_string(state(dir.path()).join(RECEIPTS_FILE)).expect("receipts");
    let rows: Vec<serde_json::Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).expect("row"))
        .collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["path"], "a.rs");
    assert_eq!(rows[0]["name"], "alpha");
    assert_eq!(rows[0]["kind"], "function");
    assert_eq!(rows[0]["interface_hash"].as_str().unwrap().len(), 64);
    assert!(
        rows[0].get("doc_hash").unwrap().is_null(),
        "doc hashes stay null until docs are extracted"
    );
}

#[tokio::test]
async fn concurrent_syncs_never_corrupt_state() {
    let dir = fixture(&[
        ("a.rs", "pub fn alpha() {}\n"),
        ("b.py", "def beta():\n    pass\n"),
    ]);
    let mut handles = Vec::new();
    for _ in 0..8 {
        let root = dir.path().to_path_buf();
        let home = state(dir.path());
        handles.push(tokio::spawn(async move {
            run_sync(&root, &home, runtime(), &caps()).await
        }));
    }
    for handle in handles {
        handle.await.expect("task").expect("concurrent sync holds");
    }
    let manifest =
        std::fs::read_to_string(state(dir.path()).join(MANIFEST_FILE)).expect("manifest");
    let mut paths: Vec<String> = Vec::new();
    for line in manifest.lines() {
        let row: serde_json::Value = serde_json::from_str(line).expect("every line parses");
        paths.push(row["path"].as_str().expect("path").to_string());
    }
    paths.sort_unstable();
    assert_eq!(paths, vec!["a.rs".to_string(), "b.py".to_string()]);
    let marker: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(state(dir.path()).join("generation.json")).expect("marker"),
    )
    .expect("marker parses");
    assert_eq!(marker["version"], SCHEMA_VERSION);
}

#[tokio::test]
async fn sync_builds_a_searchable_index() {
    let dir = fixture(&[("a.rs", "pub fn alpha() {}\n")]);
    sync(dir.path()).await;
    let conn = super::index::open_readonly(&state(dir.path()).join(super::index::INDEX_FILE))
        .expect("index opens");
    let hits = super::index::search(&conn, "alpha", 10, &super::index::SearchFilter::all())
        .expect("search");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path, "a.rs");
    assert_eq!(hits[0].name, "alpha");
}

#[tokio::test]
async fn resync_keeps_the_index_current() {
    let dir = fixture(&[
        ("a.rs", "pub fn alpha() {}\n"),
        ("b.rs", "pub fn beta() {}\n"),
    ]);
    sync(dir.path()).await;
    std::fs::write(dir.path().join("a.rs"), "pub fn alpha2() {}\n").expect("edit");
    std::fs::remove_file(dir.path().join("b.rs")).expect("delete");
    sync(dir.path()).await;
    let conn = super::index::open_readonly(&state(dir.path()).join(super::index::INDEX_FILE))
        .expect("index opens");
    let renamed = super::index::search(&conn, "alpha2", 10, &super::index::SearchFilter::all())
        .expect("search");
    assert!(renamed.iter().any(|hit| hit.path == "a.rs"));
    let purged = super::index::search(&conn, "beta", 10, &super::index::SearchFilter::all())
        .expect("search");
    assert!(purged.is_empty(), "deleted file leaves no index rows");
}

#[tokio::test]
async fn state_dir_holds_no_ann_artifacts() {
    let dir = fixture(&[("a.rs", "pub fn alpha() {}\n")]);
    sync(dir.path()).await;
    let mut names: Vec<String> = std::fs::read_dir(state(dir.path()))
        .expect("read")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort_unstable();
    names.retain(|name| !name.ends_with("-wal") && !name.ends_with("-shm"));
    assert_eq!(
        names,
        vec![
            "files.json".to_string(),
            "generation.json".to_string(),
            "index.db".to_string(),
            "manifest.jsonl".to_string(),
            "receipts.jsonl".to_string(),
        ]
    );
}

#[tokio::test]
async fn receipts_earn_doc_hashes_for_documented_symbols() {
    let dir = fixture(&[("a.rs", "/// Loads the file.\nfn alpha() {}\nfn bare() {}\n")]);
    sync(dir.path()).await;
    let text = std::fs::read_to_string(state(dir.path()).join(RECEIPTS_FILE)).expect("receipts");
    let rows: Vec<serde_json::Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).expect("row"))
        .collect();
    assert_eq!(rows.len(), 2);
    let documented = rows
        .iter()
        .find(|row| row["name"] == "alpha")
        .expect("alpha");
    let plain = rows.iter().find(|row| row["name"] == "bare").expect("bare");
    assert_eq!(
        documented["doc_hash"].as_str().unwrap_or_default().len(),
        64
    );
    assert!(plain.get("doc_hash").unwrap().is_null());
    sync(dir.path()).await;
    let again = std::fs::read_to_string(state(dir.path()).join(RECEIPTS_FILE)).expect("receipts");
    assert_eq!(text, again, "converged resync rewrites nothing");
}

/// Fragment bytes for convergence proofs: identity plus content
/// plus doc, the fields a stale caller name would move.
fn fragment_bytes(state_dir: &Path) -> Vec<(String, String, String)> {
    let conn =
        super::index::open_readonly(&state_dir.join(super::index::INDEX_FILE)).expect("open");
    let mut statement = conn
        .prepare("SELECT id, content_text, doc FROM fragments ORDER BY id")
        .expect("prepare");
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("query")
        .map(|row| row.expect("row"))
        .collect()
}

#[tokio::test]
async fn added_caller_reparses_its_callee() {
    let dir = fixture(&[("a.rs", "fn alpha() -> u64 {\n    1\n}\n")]);
    sync(dir.path()).await;
    std::fs::write(
        dir.path().join("b.rs"),
        "fn beta() -> u64 {\n    alpha()\n}\n",
    )
    .expect("write");
    sync(dir.path()).await;
    let grown = fragment_bytes(&state(dir.path()));
    // Fresh control: both files synced together from scratch.
    let fresh_dir = fixture(&[
        ("a.rs", "fn alpha() -> u64 {\n    1\n}\n"),
        ("b.rs", "fn beta() -> u64 {\n    alpha()\n}\n"),
    ]);
    sync(fresh_dir.path()).await;
    let fresh = fragment_bytes(&state(fresh_dir.path()));
    assert_eq!(grown, fresh, "staged syncs converge with a fresh build");
}

#[tokio::test]
async fn removed_caller_reparses_its_callee() {
    let dir = fixture(&[
        ("a.rs", "fn alpha() -> u64 {\n    1\n}\n"),
        ("b.rs", "fn beta() -> u64 {\n    alpha()\n}\n"),
    ]);
    sync(dir.path()).await;
    std::fs::remove_file(dir.path().join("b.rs")).expect("delete");
    sync(dir.path()).await;
    let grown = fragment_bytes(&state(dir.path()));
    let fresh_dir = fixture(&[("a.rs", "fn alpha() -> u64 {\n    1\n}\n")]);
    sync(fresh_dir.path()).await;
    let fresh = fragment_bytes(&state(fresh_dir.path()));
    assert_eq!(grown, fresh, "deletion converges with a fresh build");
}
