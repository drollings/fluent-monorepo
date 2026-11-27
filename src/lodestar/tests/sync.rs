//! Change-gating, generation-guard, and loud-failure tests: fresh-tree
//! init, hostile-state refusal, unconfigured warnings, empty-selection
//! failure, stat+hash gating, purge, eval exclusion, receipts, and
//! concurrent-sync safety. Hermetic: tempdirs, no network, no model.

use super::sync::{
    AUDIT_FILE, MANIFEST_FILE, RECEIPTS_FILE, SCHEMA_VERSION, SyncConfig, SyncError, decide,
    is_eval_excluded, run_sync, run_sync_with, select,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn set_mtime(path: &Path, time: std::time::SystemTime) {
    std::fs::File::options()
        .write(true)
        .open(path)
        .expect("open for mtime")
        .set_modified(time)
        .expect("mtime sets");
}

fn audit_cursor_of(state_dir: &Path) -> u64 {
    std::fs::read_to_string(state_dir.join(AUDIT_FILE))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|row| row.get("cursor").and_then(serde_json::Value::as_u64))
        .unwrap_or(0)
}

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
    names.retain(|name| {
        name != "query_hits.jsonl"
            || !std::fs::read_to_string(state(dir.path()).join(name))
                .unwrap_or_default()
                .trim()
                .is_empty()
    });
    assert_eq!(
        names,
        vec![
            "audit.json".to_string(),
            "files.json".to_string(),
            "generation.json".to_string(),
            "granularity.json".to_string(),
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

fn read_receipts(state: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(state.join(RECEIPTS_FILE))
        .expect("receipts")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("row parses"))
        .collect()
}

#[tokio::test]
async fn receipts_carry_content_hashes() {
    let dir = fixture(&[("a.rs", "fn alpha() -> u64 {\n    1\n}\n")]);
    sync(dir.path()).await;
    let rows = read_receipts(&state(dir.path()));
    assert_eq!(rows.len(), 1);
    assert!(
        rows[0]
            .get("content_hash")
            .and_then(|v| v.as_str())
            .is_some_and(|h| !h.is_empty())
    );
}

#[test]
fn unchanged_symbols_detects_body_edits() {
    let plugins = super::extract::plugins();
    let before = "fn alpha() -> u64 {\n    1\n}\nfn beta() -> u64 {\n    2\n}\n";
    let after = "fn alpha() -> u64 {\n    1\n}\nfn beta() -> u64 {\n    3\n}\n";
    let table = |text: &str| {
        super::extract::extract_file(&plugins, "a.rs", text)
            .expect("extract")
            .expect("claimed")
    };
    let prior_rows = super::sync::receipt_rows(&table(before), before);
    let fresh = super::sync::symbol_hashes(&table(after), after);
    let unchanged = super::sync::unchanged_symbols(
        &prior_rows,
        &fresh,
        &std::collections::BTreeSet::new(),
        false,
    );
    assert!(
        unchanged.contains(&("a.rs".to_string(), "alpha".to_string())),
        "untouched symbol stays skipped"
    );
    assert!(
        !unchanged.contains(&("a.rs".to_string(), "beta".to_string())),
        "body edit re-derives"
    );
}

#[test]
fn unchanged_symbols_ignores_edge_touched_files() {
    let plugins = super::extract::plugins();
    let text = "fn alpha() -> u64 {\n    1\n}\n";
    let table = super::extract::extract_file(&plugins, "a.rs", text)
        .expect("extract")
        .expect("claimed");
    let prior_rows = super::sync::receipt_rows(&table, text);
    let fresh = super::sync::symbol_hashes(&table, text);
    let mut extra = std::collections::BTreeSet::new();
    extra.insert("a.rs".to_string());
    let unchanged = super::sync::unchanged_symbols(&prior_rows, &fresh, &extra, false);
    assert!(unchanged.is_empty(), "edge-touched files rewrite fully");
}

#[test]
fn unchanged_symbols_empty_without_index() {
    let plugins = super::extract::plugins();
    let text = "fn alpha() -> u64 {\n    1\n}\n";
    let table = super::extract::extract_file(&plugins, "a.rs", text)
        .expect("extract")
        .expect("claimed");
    let prior_rows = super::sync::receipt_rows(&table, text);
    let fresh = super::sync::symbol_hashes(&table, text);
    let unchanged = super::sync::unchanged_symbols(
        &prior_rows,
        &fresh,
        &std::collections::BTreeSet::new(),
        true,
    );
    assert!(unchanged.is_empty(), "missing index writes everything");
}

#[tokio::test]
async fn single_symbol_edit_rewrites_few_fragments() {
    let dir = fixture(&[(
        "a.rs",
        "fn alpha() -> u64 {\n    1\n}\nfn beta() -> u64 {\n    2\n}\nfn gamma() -> u64 {\n    3\n}\n",
    )]);
    sync(dir.path()).await;
    std::fs::write(
        dir.path().join("a.rs"),
        "fn alpha() -> u64 {\n    1\n}\nfn beta() -> u64 {\n    42\n}\nfn gamma() -> u64 {\n    3\n}\n",
    )
    .expect("edit one symbol body");
    let report = sync(dir.path()).await;
    assert!(
        report.fragments_rewritten <= 5,
        "one edit re-derives a few fragments: {}",
        report.fragments_rewritten
    );
    assert!(report.fragments_rewritten >= 1, "the edit lands");
}

#[test]
fn audit_selection_is_deterministic_and_rotates() {
    let files: Vec<String> = (0..16).map(|i| format!("m{i:02}.rs")).collect();
    let first = super::sync::audit_selection(&files, 7, 4);
    assert_eq!(
        first,
        super::sync::audit_selection(&files, 7, 4),
        "same cursor, same sample"
    );
    assert_eq!(first.len(), 4);
    assert_ne!(
        first,
        super::sync::audit_selection(&files, 8, 4),
        "the cursor advances the window"
    );
    let mut seen = std::collections::BTreeSet::new();
    for cursor in 0..4u64 {
        seen.extend(super::sync::audit_selection(&files, cursor, 4));
    }
    assert_eq!(seen.len(), files.len(), "windows walk the whole corpus");
    assert!(super::sync::audit_selection(&[], 0, 4).is_empty());
    assert!(super::sync::audit_selection(&files, 0, 0).is_empty());
}

#[tokio::test]
async fn clock_skew_without_content_change_stays_converged() {
    let dir = fixture(&[
        ("a.rs", "fn alpha() -> u64 {\n    1\n}\n"),
        ("b.rs", "fn beta() -> u64 {\n    2\n}\n"),
    ]);
    sync(dir.path()).await;
    let before = std::fs::read_to_string(state(dir.path()).join(MANIFEST_FILE)).expect("manifest");
    let before_fragments = fragment_bytes(&state(dir.path()));
    set_mtime(
        &dir.path().join("a.rs"),
        std::time::SystemTime::now() + std::time::Duration::from_secs(3600),
    );
    set_mtime(
        &dir.path().join("b.rs"),
        std::time::SystemTime::now() - std::time::Duration::from_hours(24),
    );
    let report = sync(dir.path()).await;
    assert_eq!(report.changed, 0, "skew without drift changes nothing");
    assert_eq!(
        before,
        std::fs::read_to_string(state(dir.path()).join(MANIFEST_FILE)).expect("manifest"),
        "skewed resync rewrites no manifest rows"
    );
    assert_eq!(
        before_fragments,
        fragment_bytes(&state(dir.path())),
        "skewed resync rewrites no fragments"
    );
    assert_eq!(report.fragments_rewritten, 0);
}

#[tokio::test]
async fn lying_clock_drift_is_caught_by_the_audit() {
    let before = "fn alpha() -> u64 {\n    1\n}\n";
    let after = "fn alpha() -> u64 {\n    7\n}\n";
    assert_eq!(before.len(), after.len(), "same-size swap keeps stat");
    let dir = fixture(&[("a.rs", before), ("b.rs", "fn beta() -> u64 {\n    2\n}\n")]);
    sync(dir.path()).await;
    let mtime = std::fs::metadata(dir.path().join("a.rs"))
        .expect("meta")
        .modified()
        .expect("mtime");
    std::fs::write(dir.path().join("a.rs"), after).expect("drift");
    set_mtime(&dir.path().join("a.rs"), mtime);
    let report = sync(dir.path()).await;
    assert_eq!(report.changed, 1, "the audit fails the drifted file back");
    let grown = fragment_bytes(&state(dir.path()));
    let fresh_dir = fixture(&[("a.rs", after), ("b.rs", "fn beta() -> u64 {\n    2\n}\n")]);
    sync(fresh_dir.path()).await;
    assert_eq!(
        grown,
        fragment_bytes(&state(fresh_dir.path())),
        "audit-caught drift converges with a fresh build"
    );
}

#[tokio::test]
async fn query_hit_drift_is_caught_in_one_sync() {
    let bodies: Vec<(String, String)> = (0..12)
        .map(|i| {
            (
                format!("m{i:02}.rs"),
                format!("fn f{i:02}() -> u64 {{\n    {i}\n}}\n"),
            )
        })
        .collect();
    let refs: Vec<(&str, &str)> = bodies
        .iter()
        .map(|(path, body)| (path.as_str(), body.as_str()))
        .collect();
    let dir = fixture(&refs);
    sync(dir.path()).await;
    let cursor = audit_cursor_of(&state(dir.path()));
    let sorted: Vec<String> = bodies.iter().map(|(path, _)| path.clone()).collect();
    let sample: std::collections::BTreeSet<String> =
        super::sync::audit_selection(&sorted, cursor, super::sync::AUDIT_SAMPLE)
            .into_iter()
            .collect();
    let victim = bodies
        .iter()
        .map(|(path, _)| path.clone())
        .find(|path| !sample.contains(path))
        .expect("a corpus larger than the sample leaves an unaudited file");
    let victim_body = bodies
        .iter()
        .find(|(path, _)| path == &victim)
        .map(|(_, body)| body.clone())
        .expect("victim body");
    // Same-size swap: flip one body-line digit, keeping stat plausible.
    let digit = victim_body
        .lines()
        .find(|line| line.starts_with("    "))
        .and_then(|line| line.chars().find(char::is_ascii_digit))
        .expect("body digit");
    let flipped = if digit == '9' { '8' } else { '9' };
    let drifted: String = victim_body
        .lines()
        .map(|line| {
            if line.starts_with("    ") {
                line.replacen(digit, &flipped.to_string(), 1)
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    assert_eq!(victim_body.len(), drifted.len(), "the swap keeps stat");
    // Plant the drift under a lying clock: bytes move, stat stays.
    let mtime = std::fs::metadata(dir.path().join(&victim))
        .expect("meta")
        .modified()
        .expect("mtime");
    std::fs::write(dir.path().join(&victim), &drifted).expect("drift");
    set_mtime(&dir.path().join(&victim), mtime);
    let stale_fragments = fragment_bytes(&state(dir.path()));
    let report = sync(dir.path()).await;
    assert_eq!(
        stale_fragments,
        fragment_bytes(&state(dir.path())),
        "an unaudited lying-clock drift is not caught by sampling alone"
    );
    assert_eq!(report.fragments_rewritten, 0);
    super::sync::record_query_hit(&state(dir.path()), &victim).expect("hit records");
    let report = sync(dir.path()).await;
    assert_eq!(report.changed, 1, "the query-hit rule fails the file back");
    let fresh_refs: Vec<(String, String)> = bodies
        .iter()
        .map(|(path, body)| {
            if path == &victim {
                (path.clone(), drifted.clone())
            } else {
                (path.clone(), body.clone())
            }
        })
        .collect();
    let fresh_arg: Vec<(&str, &str)> = fresh_refs
        .iter()
        .map(|(path, body)| (path.as_str(), body.as_str()))
        .collect();
    let fresh_dir = fixture(&fresh_arg);
    sync(fresh_dir.path()).await;
    assert_eq!(
        fragment_bytes(&state(dir.path())),
        fragment_bytes(&state(fresh_dir.path())),
        "query-hit-caught drift converges with a fresh build"
    );
}

#[tokio::test]
async fn converged_resync_skips_index_and_state_writes() {
    let dir = fixture(&[("a.rs", "pub fn alpha() {}\n")]);
    sync(dir.path()).await;
    sync(dir.path()).await;
    let home = state(dir.path());
    let stamp = |name: &str| {
        std::fs::metadata(home.join(name))
            .expect("state file")
            .modified()
            .expect("mtime")
    };
    let index_before = stamp(super::index::INDEX_FILE);
    let manifest_before = stamp(MANIFEST_FILE);
    let states_before = stamp(super::sync::STATES_FILE);
    let receipts_before = stamp(super::sync::RECEIPTS_FILE);
    std::thread::sleep(std::time::Duration::from_millis(10));
    let report = sync(dir.path()).await;
    assert_eq!(report.fragments_rewritten, 0);
    assert_eq!(report.changed, 0);
    assert_eq!(
        stamp(super::index::INDEX_FILE),
        index_before,
        "no index work"
    );
    assert_eq!(stamp(MANIFEST_FILE), manifest_before, "no manifest rewrite");
    assert_eq!(
        stamp(super::sync::STATES_FILE),
        states_before,
        "no states rewrite"
    );
    assert_eq!(
        stamp(super::sync::RECEIPTS_FILE),
        receipts_before,
        "no receipts rewrite"
    );
}

#[test]
fn query_hits_cap_dedups_and_evicts_deterministically() {
    let hits: std::collections::BTreeSet<String> =
        (0..300).map(|i| format!("m{i:03}.rs")).collect();
    let capped = super::sync::capped_query_hits(hits);
    assert_eq!(capped.len(), super::sync::QUERY_HITS_CAP);
    let hits2: std::collections::BTreeSet<String> =
        (0..300).map(|i| format!("m{i:03}.rs")).collect();
    assert_eq!(capped, super::sync::capped_query_hits(hits2));
}

#[tokio::test]
async fn query_hits_compact_and_consume_and_clear() {
    let dir = fixture(&[("a.rs", "pub fn alpha() {}\n")]);
    sync(dir.path()).await;
    let home = state(dir.path());
    for i in 0..300 {
        super::sync::record_query_hit(&home, &format!("m{i:03}.rs")).expect("hit records");
    }
    let text = std::fs::read_to_string(home.join(super::sync::QUERY_HITS_FILE)).expect("hits");
    let lines = text.lines().filter(|l| !l.trim().is_empty()).count();
    assert!(
        lines <= super::sync::QUERY_HITS_CAP * 2 + 10,
        "compaction bounds growth: {lines}"
    );
    super::sync::record_query_hit(&home, "a.rs").expect("hit records");
    let report = sync(dir.path()).await;
    assert_eq!(report.changed, 0);
    let after =
        std::fs::read_to_string(home.join(super::sync::QUERY_HITS_FILE)).unwrap_or_default();
    assert!(
        after.trim().is_empty(),
        "successful sync consumes telemetry"
    );
    super::sync::record_query_hit(&home, "a.rs").expect("re-serve");
    let hits = super::sync::load_query_hits(&home);
    assert!(hits.contains("a.rs"), "re-served path reappears");
}

#[test]
fn audit_walk_covers_corpus_within_bound() {
    let files: Vec<String> = (0..24).map(|i| format!("m{i:02}.rs")).collect();
    let mut seen = std::collections::BTreeSet::new();
    let rounds = files.len().div_ceil(super::sync::AUDIT_SAMPLE);
    for cursor in 0..rounds as u64 {
        seen.extend(super::sync::audit_selection(
            &files,
            cursor,
            super::sync::AUDIT_SAMPLE,
        ));
    }
    assert_eq!(seen.len(), files.len(), "rotation walks the corpus");
}

#[test]
fn granularity_probe_is_stable_and_power_of_ten() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = state(dir.path());
    std::fs::create_dir_all(&home).expect("mkdirs");
    let first = super::sync::probe_granularity(&home);
    let second = super::sync::probe_granularity(&home);
    assert_eq!(first, second, "cached quantum is stable");
    assert!(
        first == 1 || first == 1_000 || first == 1_000_000 || first == 2_000_000_000,
        "quantum is a known granularity: {first}"
    );
}

#[test]
fn quantum_gate_matches_exact_on_zero_and_hashes_inside() {
    let prior: BTreeMap<String, super::sync::FileState> = [(
        "a.rs".to_string(),
        super::sync::FileState {
            size_bytes: 10,
            mtime_ns: 1_000_000_000,
            hash: "h".to_string(),
        },
    )]
    .into_iter()
    .collect();
    let exact = super::sync::decide(&prior, &[("a.rs".to_string(), 10, 1_000_000_000)]);
    assert_eq!(exact.unchanged, vec!["a.rs".to_string()]);
    let drifted = super::sync::decide_with_quantum(
        &prior,
        &[("a.rs".to_string(), 10, 1_000_000_001)],
        1_000_000,
    );
    assert_eq!(drifted.stale, vec!["a.rs".to_string()]);
    let outside = super::sync::decide_with_quantum(
        &prior,
        &[("a.rs".to_string(), 10, 2_000_000_000)],
        1_000_000,
    );
    assert_eq!(outside.stale, vec!["a.rs".to_string()]);
}

#[test]
fn caller_less_batches_carry_no_caller_attached_calls() {
    let plugins = super::extract::plugins();
    let text = "fn alpha() -> u64 {\n    1\n}\n";
    let table = super::extract::extract_file(&plugins, "a.rs", text)
        .expect("extract")
        .expect("claimed");
    let batch = vec![("a.rs".to_string(), table)];
    let calls = super::index::normalized_calls(&batch);
    assert!(
        calls.iter().all(|call| call.caller.is_none()),
        "pure computation carries no caller-attached edge"
    );
}

#[tokio::test]
async fn caller_less_edit_leaves_neighbor_fragments_untouched() {
    let dir = fixture(&[
        ("a.rs", "fn alpha() -> u64 {\n    1\n}\n"),
        ("b.rs", "fn beta() -> u64 {\n    2\n}\n"),
    ]);
    sync(dir.path()).await;
    let before = fragment_bytes(&state(dir.path()));
    std::fs::write(dir.path().join("a.rs"), "fn alpha() -> u64 {\n    9\n}\n").expect("edit");
    let report = sync(dir.path()).await;
    assert_eq!(report.changed, 1);
    let after = fragment_bytes(&state(dir.path()));
    let b_before: Vec<_> = before
        .into_iter()
        .filter(|(id, _, _)| id.starts_with("b.rs"))
        .collect();
    let b_after: Vec<_> = after
        .into_iter()
        .filter(|(id, _, _)| id.starts_with("b.rs"))
        .collect();
    assert_eq!(
        b_before, b_after,
        "caller-less edit never moves neighbor rows"
    );
}
