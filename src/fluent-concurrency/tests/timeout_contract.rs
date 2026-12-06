use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use fluent_wvr::prelude::*;
use internment::ArcIntern;

struct BlockingUnit {
    name: ArcIntern<str>,
    sleep_ms: u64,
    finished: Arc<AtomicBool>,
}

impl WvrWorkUnit for BlockingUnit {
    fn name(&self) -> &str {
        &self.name
    }
    fn depends(&self) -> &[ArcIntern<str>] {
        &[]
    }
    fn provides(&self) -> &[ArcIntern<str>] {
        &[]
    }
    fn execute(&self, _ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        std::thread::sleep(Duration::from_millis(self.sleep_ms));
        self.finished.store(true, Ordering::SeqCst);
        Ok(WorkOutput::ok("blocked"))
    }
}

impl WvrFieldAccess for BlockingUnit {
    fn set_field(&mut self, _: &str, _: &str) -> Result<(), FieldError> {
        Err(FieldError::NotFound("none".into()))
    }
    fn get_field(&self, _: &str) -> Result<String, FieldError> {
        Err(FieldError::NotFound("none".into()))
    }
    fn field_names(&self) -> &'static [&'static str] {
        &[]
    }
}

impl WvrDescribable for BlockingUnit {
    fn describe(&self) -> serde_json::Value {
        serde_json::json!({})
    }
}

fluent_wvr::impl_wvr_component!(BlockingUnit);

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn whole_unit_budget_reports_late_completed_never_cancelled() {
    let finished = Arc::new(AtomicBool::new(false));
    let unit: Arc<dyn WvrComponent> = Arc::new(BlockingUnit {
        name: ArcIntern::from("blocking-twice-budget"),
        sleep_ms: 100,
        finished: Arc::clone(&finished),
    });
    let rt = crate::tokio_runtime();
    let mut batch = crate::batch::SupervisedBatch::new(rt, CapabilitySet::new());
    let mut ctx = WorkContext::for_unit(&*unit, CapabilitySet::new());
    ctx.timeout = std::time::Duration::from_millis(50);
    ctx.max_retries = 0;
    batch.register_with_context(unit, ctx).unwrap();
    let start = Instant::now();
    let summary = batch.await;
    assert_eq!(summary.completed.len(), 1);
    assert_eq!(summary.cancelled.len(), 0);
    assert_eq!(summary.failed.len(), 0);
    assert_eq!(summary.panicked.len(), 0);
    assert!(start.elapsed() >= Duration::from_millis(100));
    assert!(finished.load(Ordering::SeqCst));
}

/// An async attempt parked past its whole-unit budget is dropped: the drop
/// runs (flag set), the retry builds a fresh attempt that succeeds
/// immediately, and no zombie overlaps it — exactly one completion.
#[tokio::test]
async fn async_attempt_dropped_on_timeout_never_zombie() {
    use std::sync::atomic::AtomicUsize;
    struct DropFlag(Arc<AtomicBool>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let dropped = Arc::new(AtomicBool::new(false));
    let attempts = Arc::new(AtomicUsize::new(0));
    let mut batch =
        crate::batch::SupervisedBatch::new(crate::tokio_runtime(), CapabilitySet::new());
    batch
        .register_async(
            "parked",
            &[],
            &[],
            WorkContext {
                timeout: Duration::from_millis(50),
                max_retries: 5,
                ..WorkContext::default()
            },
            {
                let dropped = Arc::clone(&dropped);
                let attempts = Arc::clone(&attempts);
                move || {
                    let dropped = Arc::clone(&dropped);
                    let attempts = Arc::clone(&attempts);
                    async move {
                        let n = attempts.fetch_add(1, Ordering::SeqCst);
                        if n == 0 {
                            // First attempt parks past the budget holding a
                            // drop witness: the timeout must drop it.
                            let _flag = DropFlag(Arc::clone(&dropped));
                            tokio::time::sleep(Duration::from_secs(5)).await;
                        }
                        Ok(WorkOutput::ok("recovered"))
                    }
                }
            },
        )
        .unwrap();
    let start = Instant::now();
    let summary = batch.await;
    assert!(summary.completed.is_empty());
    assert!(summary.failed.is_empty());
    assert!(summary.panicked.is_empty());
    assert_eq!(summary.cancelled.len(), 1);
    match &summary.cancelled[..] {
        [crate::batch::SupervisedBatchEvent::Cancelled { reason, .. }] => {
            assert!(
                matches!(reason, crate::batch::CancelReason::Timeout),
                "parked attempt times out, got {reason:?}"
            );
        }
        other => panic!("expected single Timeout cancellation, got {other:?}"),
    }
    assert!(dropped.load(Ordering::SeqCst), "parked attempt was dropped");
    assert_eq!(
        attempts.load(Ordering::SeqCst),
        1,
        "the budget applies to the whole unit, not per attempt"
    );
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "no zombie: finished without waiting out the parked sleep"
    );
}

#[tokio::test(start_paused = true)]
async fn runtime_sleep_drives_backoff_and_timeout() {
    use crate::runtime::test::TestRuntime;
    use std::sync::Mutex;
    let rt: Arc<dyn fluent_wvr::WvrRuntime> =
        Arc::new(TestRuntime::new(tokio::runtime::Handle::current(), 11));
    // Retry half: one transient failure, then success, across a 60s backoff.
    let attempts = Arc::new(AtomicUsize::new(0));
    let mut batch = crate::batch::SupervisedBatch::new_with_config(
        Arc::clone(&rt),
        CapabilitySet::new(),
        crate::batch::SupervisedBatchConfig {
            backoff_base: Duration::from_secs(60),
            backoff_jitter_pct: 0,
            ..crate::batch::SupervisedBatchConfig::default()
        },
    );
    batch
        .register_async(
            "flaky",
            &[],
            &[],
            WorkContext {
                timeout: Duration::ZERO,
                max_retries: 2,
                ..WorkContext::default()
            },
            {
                let attempts = Arc::clone(&attempts);
                move || {
                    let attempts = Arc::clone(&attempts);
                    async move {
                        if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                            Err(WorkError::Dependency("transient".to_string()))
                        } else {
                            Ok(WorkOutput::ok("recovered"))
                        }
                    }
                }
            },
        )
        .unwrap();
    let handle = tokio::spawn(batch);
    tokio::time::advance(Duration::from_secs(61)).await;
    let summary = handle.await.expect("batch joins");
    assert_eq!(summary.completed.len(), 1, "retry succeeds after backoff");
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    // Timeout half: a parked attempt is dropped at the runtime-driven budget.
    let attempts = Arc::new(AtomicUsize::new(0));
    let mut batch = crate::batch::SupervisedBatch::new_with_config(
        Arc::clone(&rt),
        CapabilitySet::new(),
        crate::batch::SupervisedBatchConfig::default(),
    );
    batch
        .register_async(
            "parked",
            &[],
            &[],
            WorkContext {
                timeout: Duration::from_secs(30),
                max_retries: 5,
                ..WorkContext::default()
            },
            {
                let attempts = Arc::clone(&attempts);
                move || {
                    let attempts = Arc::clone(&attempts);
                    async move {
                        attempts.fetch_add(1, Ordering::SeqCst);
                        std::future::pending::<()>().await;
                        Ok(WorkOutput::ok("never"))
                    }
                }
            },
        )
        .unwrap();
    let handle = tokio::spawn(batch);
    tokio::time::advance(Duration::from_secs(31)).await;
    let summary = handle.await.expect("batch joins");
    assert_eq!(summary.cancelled.len(), 1);
    assert!(
        matches!(
            &summary.cancelled[0],
            crate::batch::SupervisedBatchEvent::Cancelled {
                reason: crate::batch::CancelReason::Timeout,
                ..
            }
        ),
        "parked attempt times out on virtual time"
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    let _ = Mutex::new(());
}

#[tokio::test(start_paused = true)]
async fn dependency_ordered_runs_waves_in_order() {
    use fluent_wvr_testutil::StubComponent;
    let order = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let mk = |name: &str| {
        let order = Arc::clone(&order);
        let name_owned = name.to_string();
        StubComponent::ok(name).with_handler(move |_| {
            order.lock().expect("order").push(name_owned.clone());
            Ok(WorkOutput::ok("ok"))
        })
    };
    let mut batch = crate::batch::SupervisedBatch::new_with_config(
        crate::tokio_runtime(),
        CapabilitySet::new(),
        crate::batch::SupervisedBatchConfig {
            execution_order: crate::batch::ExecutionOrder::DependencyOrdered,
            ..crate::batch::SupervisedBatchConfig::default()
        },
    );
    // Register out of order: readiness, not registration order, schedules.
    batch
        .register(Arc::new(
            mk("b").with_dep("asset-a").with_provides("asset-b"),
        ))
        .unwrap();
    batch
        .register(Arc::new(mk("a").with_provides("asset-a")))
        .unwrap();
    let summary = batch.await;
    assert_eq!(summary.completed.len(), 2);
    assert_eq!(summary.failed.len(), 0);
    assert_eq!(
        *order.lock().expect("order"),
        vec!["a".to_string(), "b".to_string()]
    );
}

#[tokio::test(start_paused = true)]
async fn dependency_ordered_cancels_dependents_without_starting() {
    use fluent_wvr_testutil::StubComponent;
    use std::sync::atomic::AtomicUsize;
    let calls = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&calls);
    let mut batch = crate::batch::SupervisedBatch::new_with_config(
        crate::tokio_runtime(),
        CapabilitySet::new(),
        crate::batch::SupervisedBatchConfig {
            execution_order: crate::batch::ExecutionOrder::DependencyOrdered,
            ..crate::batch::SupervisedBatchConfig::default()
        },
    );
    batch
        .register(Arc::new(StubComponent::fail("a").with_provides("asset-a")))
        .unwrap();
    batch
        .register(Arc::new(
            StubComponent::ok("b")
                .with_dep("asset-a")
                .with_handler(move |_| {
                    c.fetch_add(1, Ordering::SeqCst);
                    Ok(WorkOutput::ok("ok"))
                }),
        ))
        .unwrap();
    let summary = batch.await;
    assert_eq!(summary.failed.len(), 1, "prerequisite fails");
    assert_eq!(summary.completed.len(), 0);
    assert_eq!(summary.cancelled.len(), 1, "dependent cancelled");
    assert!(
        matches!(
            &summary.cancelled[0],
            crate::batch::SupervisedBatchEvent::Cancelled {
                reason: crate::batch::CancelReason::DependencyFailed,
                ..
            }
        ),
        "dependent reports DependencyFailed"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0, "dependent never started");
}
