use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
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
