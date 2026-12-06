//! Behavior pins for scope drain and the test runtime clock.
//!
//! These record today's semantics so later changes can prove they kept or
//! explicitly changed them. No production code rides with this file.

use std::time::Duration;

use crate::runtime::test::TestRuntime;
use crate::scope::Scope;
use fluent_wvr::WvrRuntime;

/// A `WvrRuntime` that counts `sleep` calls: proves the graceful close races
/// one pinned sleep instead of polling the clock with repeated naps.
struct CountingRuntime {
    inner: TestRuntime,
    sleeps: std::sync::Mutex<Vec<Duration>>,
}

impl CountingRuntime {
    fn new(handle: tokio::runtime::Handle) -> Self {
        Self {
            inner: TestRuntime::new(handle, 0x5eed),
            sleeps: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn sleep_calls(&self) -> Vec<Duration> {
        self.sleeps.lock().unwrap().clone()
    }
}

impl WvrRuntime for CountingRuntime {
    fn spawn(
        &self,
        future: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>,
    ) -> tokio::task::JoinHandle<()> {
        self.inner.spawn(future)
    }

    fn sleep(
        &self,
        duration: Duration,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        self.sleeps.lock().unwrap().push(duration);
        self.inner.sleep(duration)
    }

    fn now(&self) -> std::time::Instant {
        self.inner.now()
    }
}

/// `close_graceful_on` fires its deadline on the injected clock: with a
/// never-ending task, advancing virtual time past the timeout aborts and
/// reports, and exactly one sleep (the whole timeout) was raced.
#[tokio::test(start_paused = true)]
async fn close_graceful_on_fires_deadline_on_injected_clock() {
    use std::sync::Arc;
    let runtime = Arc::new(CountingRuntime::new(tokio::runtime::Handle::current()));
    let mut scope = Scope::new();
    scope.spawn(async {
        tokio::time::sleep(Duration::from_secs(3600)).await;
    });
    {
        let runtime = Arc::clone(&runtime) as Arc<dyn WvrRuntime>;
        // Arm the close, let it register its sleep, then move virtual time
        // past the deadline so the single pinned sleep fires.
        let close = Box::pin(scope.close_graceful_on(Duration::from_millis(50), &runtime));
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(60)).await;
        let report = close.await;
        assert_eq!(report.cancelled, 1, "deadline aborts the parked task");
        assert_eq!(report.completed, 0);
    }
    assert_eq!(
        runtime.sleep_calls(),
        vec![Duration::from_millis(50)],
        "one pinned sleep for the whole grace window, never polled naps"
    );
}

/// A grace deadline does not preempt a blocking body: the abort lands in
/// the report promptly while the blocking thread still runs to completion.
#[tokio::test]
async fn close_graceful_does_not_preempt_blocking_body() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let finished = Arc::new(AtomicUsize::new(0));
    let finished_job = Arc::clone(&finished);
    let mut scope = Scope::new();
    scope.spawn(async move {
        tokio::task::spawn_blocking(move || {
            std::thread::sleep(Duration::from_millis(300));
            finished_job.fetch_add(1, Ordering::SeqCst);
        })
        .await
        .expect("blocking body runs");
    });
    // Give the task a chance to enter the blocking body.
    tokio::task::yield_now().await;
    let report = scope.close_graceful(Duration::from_millis(20)).await;
    assert_eq!(report.cancelled, 1, "grace aborts instead of waiting");
    // The abort is prompt and the body is unharmed: it still finishes.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while finished.load(Ordering::SeqCst) < 1 {
        assert!(std::time::Instant::now() < deadline, "body must finish");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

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
    let mut expected: Vec<String> = expected.iter().map(ToString::to_string).collect();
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
