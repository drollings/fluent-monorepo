//! Watch tests: debouncer stability windows, rename pairing, and
//! kill-during-write convergence through the commit-ordered sync.
//! The live-filesystem reload proof lives with the `watch` verb
//! (T7); these pin the contracts that make it safe. Hermetic:
//! virtual timestamps, tempdirs, no network.

use super::watch::{DEFAULT_DEBOUNCE, Debouncer};
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn at(base: Instant, ms: u64) -> Instant {
    base + Duration::from_millis(ms)
}

#[test]
fn unstable_paths_wait_out_the_window() {
    let start = Instant::now();
    let mut debouncer = Debouncer::new(Duration::from_millis(500));
    debouncer.record_at(PathBuf::from("a.rs"), at(start, 0));
    assert!(debouncer.take_ready_at(at(start, 100)).is_empty());
    debouncer.record_at(PathBuf::from("a.rs"), at(start, 400));
    assert!(
        debouncer.take_ready_at(at(start, 800)).is_empty(),
        "re-touch restarts the window"
    );
    assert_eq!(
        debouncer.take_ready_at(at(start, 900)),
        vec![PathBuf::from("a.rs")]
    );
    assert_eq!(debouncer.pending_len(), 0, "taken paths drain");
}

#[test]
fn settled_burst_processes_settled_removals_without_stalling() {
    let start = Instant::now();
    let mut debouncer = Debouncer::new(DEFAULT_DEBOUNCE);
    debouncer.record_removal_at(PathBuf::from("old.rs"), at(start, 0));
    assert!(debouncer.take_settled_burst_at(at(start, 400)).is_none());
    let (removed, modified) = debouncer
        .take_settled_burst_at(at(start, 600))
        .expect("settled removal alone still processes");
    assert_eq!(removed, vec![PathBuf::from("old.rs")]);
    assert!(modified.is_empty());
    assert_eq!(debouncer.pending_len(), 0);
}

#[test]
fn settled_burst_waits_for_a_trailing_create() {
    let start = Instant::now();
    let mut debouncer = Debouncer::new(DEFAULT_DEBOUNCE);
    debouncer.record_removal_at(PathBuf::from("old.rs"), at(start, 0));
    debouncer.record_at(PathBuf::from("new.rs"), at(start, 650));
    assert!(
        debouncer.take_settled_burst_at(at(start, 700)).is_none(),
        "create side still inside its window"
    );
    let (removed, modified) = debouncer
        .take_settled_burst_at(at(start, 1_200))
        .expect("settled burst");
    assert_eq!(removed, vec![PathBuf::from("old.rs")]);
    assert_eq!(modified, vec![PathBuf::from("new.rs")]);
    assert_eq!(debouncer.pending_len(), 0);
}

#[test]
fn last_observation_wins_per_path() {
    let start = Instant::now();
    let mut debouncer = Debouncer::new(Duration::from_millis(100));
    debouncer.record_removal_at(PathBuf::from("a.rs"), at(start, 0));
    debouncer.record_at(PathBuf::from("a.rs"), at(start, 50));
    assert!(debouncer.take_settled_burst_at(at(start, 500)).is_none());
    assert_eq!(
        debouncer.take_ready_at(at(start, 500)),
        vec![PathBuf::from("a.rs")]
    );
}

#[test]
fn pure_modifications_take_the_ready_lane() {
    let start = Instant::now();
    let mut debouncer = Debouncer::new(Duration::from_millis(100));
    debouncer.record_at(PathBuf::from("a.rs"), at(start, 0));
    debouncer.record_at(PathBuf::from("b.rs"), at(start, 50));
    assert_eq!(
        debouncer.take_ready_at(at(start, 200)),
        vec![PathBuf::from("a.rs"), PathBuf::from("b.rs")]
    );
}

async fn sync_report(dir: &std::path::Path) -> super::sync::SyncReport {
    let rt = fluent_concurrency::tokio_runtime();
    let caps = fluent_wvr::CapabilitySet::new();
    let home = dir.join("state");
    super::sync::run_sync(dir, &home, rt, &caps)
        .await
        .expect("sync holds")
}

#[tokio::test]
async fn rename_converges_without_ghosts() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), "pub fn alpha() {}\n").expect("write");
    sync_report(dir.path()).await;
    std::fs::rename(dir.path().join("a.rs"), dir.path().join("b.rs")).expect("rename");
    let report = sync_report(dir.path()).await;
    assert_eq!(report.deleted, 1);
    assert_eq!(report.changed, 1);
    let text =
        std::fs::read_to_string(dir.path().join("state").join("manifest.jsonl")).expect("manifest");
    assert!(!text.contains("a.rs"), "old path purged");
    assert!(text.contains("b.rs"), "new path indexed");
    let db = dir.path().join("state").join("index.db");
    let conn = super::index::open_readonly(&db).expect("open");
    let hits = super::index::search(&conn, "alpha", 10, &super::index::SearchFilter::all())
        .expect("search");
    assert!(hits.iter().all(|hit| hit.path == "b.rs"));
}

#[tokio::test]
async fn move_across_dirs_converges() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), "pub fn alpha() {}\n").expect("write");
    sync_report(dir.path()).await;
    std::fs::create_dir_all(dir.path().join("pkg")).expect("mkdir");
    std::fs::rename(dir.path().join("a.rs"), dir.path().join("pkg").join("a.rs")).expect("move");
    sync_report(dir.path()).await;
    let text =
        std::fs::read_to_string(dir.path().join("state").join("manifest.jsonl")).expect("manifest");
    assert!(!text.lines().any(|line| line.contains("\"path\":\"a.rs\"")));
    assert!(text.contains("pkg/a.rs"));
}

#[tokio::test]
async fn killed_before_commit_reconverges() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), "pub fn alpha() {}\n").expect("write");
    sync_report(dir.path()).await;
    // Simulate a kill before the states commit: the gating cache is
    // gone, so the next sync re-derives everything from disk.
    std::fs::remove_file(dir.path().join("state").join("files.json")).expect("remove");
    let report = sync_report(dir.path()).await;
    assert_eq!(report.changed, 1, "unknown files reparse");
    let text =
        std::fs::read_to_string(dir.path().join("state").join("manifest.jsonl")).expect("manifest");
    assert!(text.contains("a.rs"));
}

#[tokio::test]
async fn killed_after_index_build_converges() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), "pub fn alpha() {}\n").expect("write");
    sync_report(dir.path()).await;
    std::fs::write(dir.path().join("a.rs"), "pub fn alpha2() {}\n").expect("edit");
    // Simulate a kill after the index build but before the state
    // commit: hand-apply the index half, leave manifest and states
    // behind. The next sync must reconverge instead of serving the
    // split.
    let rt = fluent_concurrency::tokio_runtime();
    let caps = fluent_wvr::CapabilitySet::new();
    let home = dir.path().join("state");
    let (parsed, tables, _) =
        super::pipeline::parse_files(dir.path(), &["a.rs".to_string()], rt.clone(), &caps)
            .await
            .expect("parse");
    assert_eq!(parsed.len(), 1);
    let upserts: Vec<(String, super::extract::FileSymbols)> = tables
        .into_iter()
        .map(|table| (table.path.clone(), table))
        .collect();
    let db = home.join("index.db");
    super::index::build_index(&db, dir.path(), &upserts, &[]).expect("index half");
    let report = sync_report(dir.path()).await;
    assert_eq!(report.changed, 1);
    let text = std::fs::read_to_string(home.join("manifest.jsonl")).expect("manifest");
    let row: serde_json::Value = serde_json::from_str(text.trim()).expect("json row");
    assert_eq!(row["path"], "a.rs");
    let live = std::fs::read(dir.path().join("a.rs")).expect("read");
    assert_eq!(
        row["hash"].as_str().unwrap(),
        common_core::hash::blake3_hex(&live),
        "manifest reconverged to live bytes"
    );
    let conn = super::index::open_readonly(&db).expect("open");
    let hits = super::index::search(&conn, "alpha2", 10, &super::index::SearchFilter::all())
        .expect("search");
    assert!(!hits.is_empty(), "index and manifest agree after the kill");
}
