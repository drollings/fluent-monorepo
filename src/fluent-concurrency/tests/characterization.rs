//! Behavior pins for scope drain and the test runtime clock.
//!
//! These record today's semantics so later changes can prove they kept or
//! explicitly changed them. No production code rides with this file.

use std::time::Duration;

use crate::runtime::test::TestRuntime;
use crate::scope::Scope;
use fluent_wvr::WvrRuntime;

/// `close` cancels parked tasks and drains them into the report: nothing
/// runs to completion past the cancel.
#[tokio::test]
async fn scope_close_aborts_then_drains() {
    let mut scope = Scope::new();
    scope.spawn(async {
        tokio::time::sleep(Duration::from_secs(3600)).await;
    });
    scope.spawn(async {
        tokio::time::sleep(Duration::from_secs(3600)).await;
    });
    let report = scope.close().await;
    assert_eq!(report.cancelled, 2, "both parked tasks are cancelled");
    assert_eq!(report.completed, 0, "nothing runs past the cancel");
    assert!(
        report.panicked.is_empty(),
        "no panic payloads expected: {:?}",
        report.panicked
    );
}

/// The async-mutex rule is mechanical, not prose: every production use of
/// `tokio::sync::Mutex` in the concurrency and decision trees is a
/// documented guard-held-across-await. An undocumented third user fails
/// this test instead of slipping into the codebase.
#[test]
fn async_mutex_users_match_the_documented_rule() {
    use std::path::PathBuf;

    // Documented users, relative to this crate's manifest dir.
    // `reconnect` is test-only scaffolding (never shipped as public API).
    let expected = ["src/flow.rs", "src/reconnect.rs", "../llm/src/gguf.rs"];
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let trees = [manifest.join("src"), manifest.join("../llm/src")];
    fn rs_files(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).expect("read_dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                rs_files(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    let mut users: Vec<String> = Vec::new();
    for tree in &trees {
        let mut files = Vec::new();
        rs_files(tree, &mut files);
        for file in files {
            let content = std::fs::read_to_string(&file).expect("read rs file");
            if content.contains("tokio::sync::Mutex") {
                let relative = file
                    .strip_prefix(tree)
                    .expect("under tree")
                    .to_string_lossy()
                    .replace('\\', "/");
                let base = if tree.ends_with("llm/src") {
                    "../llm/src"
                } else {
                    "src"
                };
                users.push(format!("{base}/{relative}"));
            }
        }
    }
    users.sort();
    let mut expected: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
    expected.sort();
    assert_eq!(
        users, expected,
        "tokio::sync::Mutex users drifted from the documented rule"
    );
}

/// The runtime inventory is prose-proof: the per-binary multi-thread
/// builder stays fresh-per-call (never a hidden global) and multi-thread
/// flavored, so a future "just share one more runtime" edit trips here.
#[test]
fn default_runtime_is_fresh_multi_thread() {
    use crate::runtime::tokio::{cpu_parallelism, default_runtime};

    assert!(cpu_parallelism() >= 1);
    for _ in 0..2 {
        let runtime = default_runtime();
        let flavor = runtime.block_on(async { tokio::runtime::Handle::current().runtime_flavor() });
        assert_eq!(
            flavor,
            tokio::runtime::RuntimeFlavor::MultiThread,
            "the binary runtime is multi-thread, built fresh per call"
        );
    }
}

/// The test clock follows Tokio virtual time: advancing paused Tokio time
/// advances what the runtime reports.
#[tokio::test(start_paused = true)]
async fn test_runtime_now_follows_tokio_virtual_time() {
    let runtime = TestRuntime::new(tokio::runtime::Handle::current(), 42);
    let before = runtime.now();
    tokio::time::advance(Duration::from_secs(60)).await;
    assert_eq!(
        runtime.now() - before,
        Duration::from_secs(60),
        "virtual advance must be observable through the seam"
    );
}

/// A joining close waits for tasks that finish on their own: completed
/// work is reported as completed, panics are still observed.
#[tokio::test]
async fn close_join_waits_for_natural_completion() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let done = Arc::new(AtomicUsize::new(0));
    let mut scope = Scope::new();
    for _ in 0..3 {
        let done = Arc::clone(&done);
        scope.spawn(async move {
            tokio::task::yield_now().await;
            done.fetch_add(1, Ordering::SeqCst);
        });
    }
    let report = scope.close_join().await;
    assert_eq!(report.completed, 3, "join waits for natural completion");
    assert_eq!(report.cancelled, 0);
    assert_eq!(done.load(Ordering::SeqCst), 3);
}

/// The joining close observes panics instead of cancelling the world.
#[tokio::test]
async fn close_join_vs_close_report_shape_matches() {
    let mut scope = Scope::new();
    scope.spawn(async {
        tokio::task::yield_now().await;
    });
    scope.spawn(async {
        panic!("join still observes this");
    });
    let report = scope.close_join().await;
    assert_eq!(report.completed, 1);
    assert_eq!(report.cancelled, 0);
    assert_eq!(report.panicked.len(), 1);
    assert_eq!(report.panicked[0], "join still observes this");
}
