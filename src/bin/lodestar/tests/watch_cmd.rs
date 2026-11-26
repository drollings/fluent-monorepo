//! Watch-mode reload: roots and the index survive watcher-driven
//! reindexing, and the loop converges after changes. Hermetic except
//! for the real filesystem watcher (tempdir, short debounce).

#[path = "common.rs"]
mod common;

use common::{lodestar_bin, run, stdout};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn state(dir: &Path) -> PathBuf {
    dir.join("state")
}

fn read_report_matching(
    lines: &mut std::io::Lines<BufReader<std::process::ChildStdout>>,
    deadline: Instant,
    what: &str,
    mut matches: impl FnMut(&serde_json::Value) -> bool,
) -> serde_json::Value {
    loop {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        let mut line = String::new();
        if let Some(Ok(next)) = lines.next() {
            line.push_str(&next);
        } else {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }
        if line.trim().is_empty() {
            continue;
        }
        let row: serde_json::Value = serde_json::from_str(&line).expect("json report");
        if matches(&row) {
            return row;
        }
    }
}

#[test]
fn watch_reload_persists_roots_and_index() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), "fn alpha() {}\n").expect("write");
    let home = state(dir.path());
    let mut child = Command::new(lodestar_bin())
        .args([
            "watch",
            "--root",
            &dir.path().to_string_lossy(),
            "--state-dir",
            &home.to_string_lossy(),
            "--debounce-ms",
            "200",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn watch");
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut lines = BufReader::new(child.stdout.take().expect("stdout")).lines();
    // Initial sync reports the seeded file; the index answers after it.
    read_report_matching(&mut lines, deadline, "initial sync", |row| {
        row.get("changed").and_then(serde_json::Value::as_u64) == Some(1)
    });
    let conn = || {
        rusqlite::Connection::open_with_flags(
            home.join("index.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .expect("index.db opens")
    };
    let count: i64 = conn()
        .query_row("SELECT COUNT(*) FROM fragments", [], |row| row.get(0))
        .expect("count");
    assert_eq!(count, 1);
    // A watcher-driven edit hot-reloads: report converges, index follows.
    std::fs::write(dir.path().join("b.rs"), "fn beta() {}\n").expect("write");
    read_report_matching(&mut lines, deadline, "hot reload", |row| {
        row.get("changed").and_then(serde_json::Value::as_u64) == Some(1)
    });
    let count: i64 = conn()
        .query_row("SELECT COUNT(*) FROM fragments", [], |row| row.get(0))
        .expect("count");
    assert_eq!(count, 2, "hot reload indexed the new file");
    // A delete purges through the same entry point.
    std::fs::remove_file(dir.path().join("a.rs")).expect("delete");
    read_report_matching(&mut lines, deadline, "the delete to purge", |row| {
        row.get("deleted").and_then(serde_json::Value::as_u64) == Some(1)
    });
    let count: i64 = conn()
        .query_row("SELECT COUNT(*) FROM fragments", [], |row| row.get(0))
        .expect("count");
    assert_eq!(count, 1, "purged file left no rows");
    // Roots survive: a fresh explain still answers against the state.
    let out = run(
        dir.path(),
        &[
            "explain",
            "--query",
            "beta",
            "--root",
            &dir.path().to_string_lossy(),
            "--state-dir",
            &home.to_string_lossy(),
        ],
    );
    assert!(out.status.success());
    let envelope: serde_json::Value = serde_json::from_str(&stdout(&out)).expect("json");
    assert_eq!(envelope["symbol"]["name"], "beta");
    child.kill().expect("kill watch");
    let _ = child.wait();
}
