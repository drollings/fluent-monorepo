//! Quad-vs-bare registration parity: the same behavior supervised through
//! `register` (full `WvrComponent`) and `register_work_unit` (bare
//! `WvrWorkUnit`) must produce identical summaries.
//!
//! Both entry points funnel into one spawn path with identical retry,
//! timeout, and cancellation accounting; these tests pin that the funnel
//! holds across completion, permanent failure, panic, dependency-failure
//! cancellation, and timeout.

use super::*;
use crate::batch::{SupervisedBatchEvent, SupervisedBatchSummary};
use fluent_wvr::{WorkContext, WorkError, WorkOutput, WvrWorkUnit};

/// Behavior-only mirror of the stub matrix: implements *only* `WvrWorkUnit`
/// (no `WvrFieldAccess`/`WvrDescribable`/`WvrComponent` impl anywhere).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Ok,
    Fail,
    Panic,
    DepFail,
}

struct Bare {
    name: ArcIntern<str>,
    mode: Mode,
    deps: Vec<ArcIntern<str>>,
    provides: Vec<ArcIntern<str>>,
}

impl Bare {
    fn ok(name: &str) -> Self {
        Self::named(name, Mode::Ok)
    }

    fn fail(name: &str) -> Self {
        Self::named(name, Mode::Fail)
    }

    fn panic(name: &str) -> Self {
        Self::named(name, Mode::Panic)
    }

    fn dep_fail(name: &str) -> Self {
        Self::named(name, Mode::DepFail)
    }

    fn named(name: &str, mode: Mode) -> Self {
        Self {
            name: ArcIntern::from(name),
            mode,
            deps: Vec::new(),
            provides: Vec::new(),
        }
    }

    fn with_dep(mut self, asset: &str) -> Self {
        self.deps.push(ArcIntern::from(asset));
        self
    }

    fn with_provides(mut self, asset: &str) -> Self {
        self.provides.push(ArcIntern::from(asset));
        self
    }
}

impl WvrWorkUnit for Bare {
    fn name(&self) -> &str {
        &self.name
    }

    fn depends(&self) -> &[ArcIntern<str>] {
        &self.deps
    }

    fn provides(&self) -> &[ArcIntern<str>] {
        &self.provides
    }

    fn execute(&self, _ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        match self.mode {
            Mode::Ok => Ok(WorkOutput::ok("bare ok")),
            Mode::Fail => Err(WorkError::execution_display("bare fail")),
            Mode::Panic => panic!("bare panic: {}", self.name),
            Mode::DepFail => Err(WorkError::Dependency(format!("bare dep: {}", self.name))),
        }
    }
}

/// Summary shape as comparable name lists: (completed, failed, panicked,
/// cancelled). Sorting makes wave-order irrelevant to the comparison.
fn shape(summary: &SupervisedBatchSummary) -> (Vec<String>, Vec<String>, Vec<String>, Vec<String>) {
    fn names(events: &[SupervisedBatchEvent]) -> Vec<String> {
        let mut out: Vec<String> = events
            .iter()
            .map(|e| {
                let name = match e {
                    SupervisedBatchEvent::Completed { name, .. }
                    | SupervisedBatchEvent::Panicked { name, .. }
                    | SupervisedBatchEvent::Failed { name, .. }
                    | SupervisedBatchEvent::Cancelled { name, .. } => name,
                };
                name.to_string()
            })
            .collect();
        out.sort();
        out
    }
    (
        names(&summary.completed),
        names(&summary.failed),
        names(&summary.panicked),
        names(&summary.cancelled),
    )
}

#[tokio::test(start_paused = true)]
async fn quad_and_bare_ok_complete_identically() {
    use fluent_wvr_testutil::StubComponent;
    tokio::time::resume();
    let mut quad = make_batch();
    quad.register(Arc::new(StubComponent::ok("ok"))).unwrap();
    let quad_summary = (&mut quad).await;
    let mut bare = make_batch();
    bare.register_work_unit(Arc::new(Bare::ok("ok"))).unwrap();
    let bare_summary = (&mut bare).await;
    assert_eq!(shape(&quad_summary), shape(&bare_summary));
    assert_eq!(shape(&quad_summary).0, vec!["ok".to_string()]);
}

#[tokio::test(start_paused = true)]
async fn quad_and_bare_fail_identically() {
    use fluent_wvr_testutil::StubComponent;
    tokio::time::resume();
    let mut quad = make_batch();
    quad.register(Arc::new(StubComponent::fail("bad"))).unwrap();
    let quad_summary = (&mut quad).await;
    let mut bare = make_batch();
    bare.register_work_unit(Arc::new(Bare::fail("bad")))
        .unwrap();
    let bare_summary = (&mut bare).await;
    assert_eq!(shape(&quad_summary), shape(&bare_summary));
    assert_eq!(shape(&quad_summary).1, vec!["bad".to_string()]);
}

#[tokio::test(start_paused = true)]
async fn quad_and_bare_panic_identically() {
    use fluent_wvr_testutil::StubComponent;
    tokio::time::resume();
    let mut quad = make_batch();
    quad.register(Arc::new(StubComponent::panic("boom")))
        .unwrap();
    let quad_summary = (&mut quad).await;
    let mut bare = make_batch();
    bare.register_work_unit(Arc::new(Bare::panic("boom")))
        .unwrap();
    let bare_summary = (&mut bare).await;
    assert_eq!(shape(&quad_summary), shape(&bare_summary));
    assert_eq!(shape(&quad_summary).2, vec!["boom".to_string()]);
}

#[tokio::test(start_paused = true)]
async fn quad_and_bare_dependency_failure_cancels_dependents_identically() {
    use fluent_wvr_testutil::StubComponent;
    tokio::time::resume();
    // Provider fails permanently and fast; the dependent stays pending on a
    // transient error (high `max_retries`) so the provider's failure cancels
    // it with `DependencyFailed` instead of racing it to completion.
    fn pending_ctx() -> WorkContext {
        WorkContext {
            max_retries: 10,
            ..WorkContext::default()
        }
    }
    let mut quad = make_batch();
    quad.register(Arc::new(
        StubComponent::fail("provider").with_provides("asset"),
    ))
    .unwrap();
    quad.register_with_context(
        Arc::new(StubComponent::dep_fail("dependent").with_dep("asset")),
        pending_ctx(),
    )
    .unwrap();
    let quad_summary = (&mut quad).await;
    let mut bare = make_batch();
    bare.register_work_unit(Arc::new(Bare::fail("provider").with_provides("asset")))
        .unwrap();
    bare.register_work_unit_with_context(
        Arc::new(Bare::dep_fail("dependent").with_dep("asset")),
        pending_ctx(),
    )
    .unwrap();
    let bare_summary = (&mut bare).await;
    assert_eq!(shape(&quad_summary), shape(&bare_summary));
    let (completed, failed, panicked, cancelled) = shape(&quad_summary);
    assert!(completed.is_empty());
    assert_eq!(failed, vec!["provider".to_string()]);
    assert!(panicked.is_empty());
    assert_eq!(cancelled, vec!["dependent".to_string()]);
}

#[tokio::test(start_paused = true)]
async fn quad_and_bare_timeout_cancel_identically() {
    use crate::batch::CancelReason;
    use fluent_wvr_testutil::StubComponent;
    tokio::time::resume();
    // Transient failure against a wall-clock budget: the retry backoff keeps
    // the unit alive past the 50ms budget, so the outer timeout fires and
    // records a `Timeout` cancellation (mirrors `test_batch_real_timeout`).
    // A permanent `Execution` failure would short-circuit to `Failed` instead.
    fn timeout_ctx() -> WorkContext {
        WorkContext {
            timeout: Duration::from_millis(50),
            max_retries: 5,
            ..WorkContext::default()
        }
    }
    let mut quad = make_batch();
    quad.register_with_context(Arc::new(StubComponent::dep_fail("slow")), timeout_ctx())
        .unwrap();
    let quad_summary = (&mut quad).await;
    let mut bare = make_batch();
    bare.register_work_unit_with_context(Arc::new(Bare::dep_fail("slow")), timeout_ctx())
        .unwrap();
    let bare_summary = (&mut bare).await;
    assert_eq!(shape(&quad_summary), shape(&bare_summary));
    assert_eq!(shape(&quad_summary).3, vec!["slow".to_string()]);
    for summary in [&quad_summary, &bare_summary] {
        match &summary.cancelled[..] {
            [crate::batch::SupervisedBatchEvent::Cancelled { reason, .. }] => {
                assert!(matches!(reason, CancelReason::Timeout));
            }
            other => panic!("expected single Timeout cancellation, got {other:?}"),
        }
    }
}
