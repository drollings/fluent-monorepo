use fluent_concurrency::scope::{Scope, ScopeCloseReport, scoped};
use fluent_wvr::{CapabilitySet, FsCapability};

#[tokio::test]
async fn denied_without_caps_allowed_with_ferry() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("probe.txt");
    std::fs::write(&path, b"hello").expect("seed file");
    let fs = FsCapability::new();
    let denied = fs.read(&path).await;
    assert!(denied.is_err());
    let caps = CapabilitySet::new().with(FsCapability::new());
    let data = scoped(caps, async {
        FsCapability::new()
            .read(&path)
            .await
            .expect("ferried read allows")
    })
    .await;
    assert_eq!(data, b"hello");
}

/// A spawned panic surfaces in the close report instead of vanishing:
/// the report names the failure and carries its payload.
#[tokio::test]
async fn close_report_surfaces_spawned_panic() {
    let mut scope = Scope::new();
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    scope.spawn(async move {
        let _ = tx.send(());
        panic!("boom-payload-marker");
    });
    // The send runs in the same synchronous segment as the panic, so a
    // received signal means the task already finished panicking — no
    // race with the abort below.
    rx.await.expect("task ran to its panic");
    let report: ScopeCloseReport = scope.close().await;
    assert_eq!(report.panicked.len(), 1);
    assert!(
        report.panicked[0].contains("boom-payload-marker"),
        "payload preserved, got: {:?}",
        report.panicked
    );
}

/// `spawn_with_output` keeps Scope ownership while returning one value:
/// the receiver resolves on completion and errors when the scope aborts.
#[tokio::test]
async fn spawn_with_output_delivers_value_and_counts_completion() {
    let mut scope = Scope::new();
    let rx = scope.spawn_with_output(async move { 41 + 1 });
    assert_eq!(rx.await.expect("task completes with value"), 42);
    let report: ScopeCloseReport = scope.close().await;
    assert_eq!(report.completed, 1);
    assert!(report.cancelled == 0 && report.panicked.is_empty());
}

/// `spawn_with_output` on an aborted scope drops the sender: the receiver
/// observes cancellation instead of hanging.
#[tokio::test]
async fn spawn_with_output_receiver_errors_on_abort() {
    let mut scope = Scope::new();
    let rx = scope.spawn_with_output(async move {
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        1
    });
    let report: ScopeCloseReport = scope.close().await;
    assert_eq!(report.cancelled, 1);
    assert!(rx.await.is_err());
}
