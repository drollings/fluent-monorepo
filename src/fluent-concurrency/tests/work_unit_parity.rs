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

// ─── Async-attempt registration parity ───

/// A transient error builds a fresh attempt per try: the factory runs once
/// per attempt until one succeeds, and the summary records one completion.
#[tokio::test(start_paused = true)]
async fn async_transient_error_builds_fresh_attempt_per_try() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    tokio::time::resume();
    let attempts = Arc::new(AtomicUsize::new(0));
    let mut batch = make_batch();
    batch
        .register_async(
            "flaky",
            &[],
            &[],
            WorkContext {
                max_retries: 5,
                timeout: Duration::ZERO,
                ..WorkContext::default()
            },
            {
                let attempts = Arc::clone(&attempts);
                move || {
                    let attempts = Arc::clone(&attempts);
                    async move {
                        let n = attempts.fetch_add(1, Ordering::SeqCst);
                        if n < 2 {
                            return Err(WorkError::Dependency("transient".into()));
                        }
                        Ok(WorkOutput::ok("recovered"))
                    }
                }
            },
        )
        .unwrap();
    let summary = (&mut batch).await;
    assert_eq!(
        summary.completed.len(),
        1,
        "fresh attempts eventually succeed"
    );
    assert!(summary.failed.is_empty());
    assert!(summary.panicked.is_empty());
    assert!(summary.cancelled.is_empty());
    assert_eq!(
        attempts.load(Ordering::SeqCst),
        3,
        "one factory call per try"
    );
}

/// A repeated async name is rejected without spawning.
#[tokio::test]
async fn async_duplicate_name_rejected() {
    let mut batch = make_batch();
    let ctx = || WorkContext::default();
    batch
        .register_async("dup", &[], &[], ctx(), || async {
            Ok(WorkOutput::ok("first"))
        })
        .unwrap();
    let err_is_duplicate = matches!(
        batch.register_async("dup", &[], &[], ctx(), || async {
            Ok(WorkOutput::ok("second"))
        }),
        Err(crate::batch::SupervisedBatchError::DuplicateName(_))
    );
    assert!(err_is_duplicate, "repeated async name must be refused");
}

/// An ungranted effect stays denied on the async path: without the
/// capability the gated call fails closed; with it, the same attempt
/// completes. Caps flow from the batch into the attempt like the sync path.
#[tokio::test]
async fn async_ungranted_effect_stays_denied() {
    let gated = || async {
        crate::io::check_capability(&crate::io::fs::FsCapability::new())
            .map_err(|e| WorkError::execution_display(e.to_string()))?;
        Ok(WorkOutput::ok("gated ok"))
    };
    let mut denied = make_batch();
    denied
        .register_async("gated", &[], &[], WorkContext::default(), gated)
        .unwrap();
    let denied_summary = (&mut denied).await;
    assert_eq!(denied_summary.failed.len(), 1, "denied effect fails");
    assert!(denied_summary.completed.is_empty());
    let mut granted = crate::batch::SupervisedBatch::new(
        crate::tokio_runtime(),
        crate::capability::default_capability_set(),
    );
    granted
        .register_async(
            "gated",
            &[],
            &[],
            WorkContext {
                caps: crate::capability::default_capability_set(),
                ..WorkContext::default()
            },
            gated,
        )
        .unwrap();
    let granted_summary = (&mut granted).await;
    assert_eq!(
        granted_summary.completed.len(),
        1,
        "granted effect completes"
    );
}

/// An async panic cancels only still-running dependents: the panicking
/// provider is `Panicked`, its parked dependent is `DependencyFailed`, and
/// an independent unit still completes.
#[tokio::test(start_paused = true)]
async fn async_panic_cancels_only_running_dependents() {
    use crate::batch::CancelReason;
    tokio::time::resume();
    let gate = Arc::new(tokio::sync::Notify::new());
    let gate_dependent = Arc::clone(&gate);
    let mut batch = make_batch();
    batch
        .register_async(
            "provider",
            &[],
            &[ArcIntern::from("asset")],
            WorkContext::default(),
            || async {
                panic!("async panic");
            },
        )
        .unwrap();
    batch
        .register_async(
            "dependent",
            &[ArcIntern::from("asset")],
            &[],
            WorkContext {
                max_retries: 10,
                ..WorkContext::default()
            },
            move || {
                let gate_dependent = Arc::clone(&gate_dependent);
                async move {
                    gate_dependent.notified().await;
                    Ok(WorkOutput::ok("dependent"))
                }
            },
        )
        .unwrap();
    batch
        .register_async("independent", &[], &[], WorkContext::default(), || async {
            Ok(WorkOutput::ok("independent"))
        })
        .unwrap();
    let summary = (&mut batch).await;
    let (completed, failed, panicked, cancelled) = shape(&summary);
    assert_eq!(completed, vec!["independent".to_string()]);
    assert!(failed.is_empty());
    assert_eq!(panicked, vec!["provider".to_string()]);
    assert_eq!(cancelled, vec!["dependent".to_string()]);
    match &summary.cancelled[..] {
        [crate::batch::SupervisedBatchEvent::Cancelled { reason, .. }] => {
            assert!(matches!(reason, CancelReason::DependencyFailed));
        }
        other => panic!("expected single DependencyFailed cancellation, got {other:?}"),
    }
}

/// A unit's `default_timeout` applies only when the context is not explicit:
/// the default registration carries the unit's own budget in the observed
/// context, while an explicit context wins untouched.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unit_default_timeout_applies_only_without_explicit_context() {
    use std::sync::Mutex;
    use std::time::Duration;
    struct TimeoutProbe {
        name: ArcIntern<str>,
        seen: Arc<Mutex<Vec<Duration>>>,
    }
    impl WvrWorkUnit for TimeoutProbe {
        fn name(&self) -> &str {
            &self.name
        }
        fn depends(&self) -> &[ArcIntern<str>] {
            &[]
        }
        fn provides(&self) -> &[ArcIntern<str>] {
            &[]
        }
        fn default_timeout(&self) -> Duration {
            Duration::from_millis(50)
        }
        fn execute(&self, ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
            self.seen.lock().unwrap().push(ctx.timeout);
            Ok(WorkOutput::ok("probed"))
        }
    }
    // Default registration carries the unit's own budget.
    let seen_default = Arc::new(Mutex::new(Vec::new()));
    let mut defaulted = make_batch();
    defaulted
        .register_work_unit(Arc::new(TimeoutProbe {
            name: ArcIntern::from("probe-default"),
            seen: Arc::clone(&seen_default),
        }))
        .unwrap();
    let defaulted_summary = (&mut defaulted).await;
    assert_eq!(defaulted_summary.completed.len(), 1);
    assert_eq!(
        *seen_default.lock().unwrap(),
        vec![Duration::from_millis(50)],
        "ordinary registration observes the unit default"
    );
    // An explicit context wins over the unit default: the unit observes the
    // caller's budget, untouched.
    let seen_explicit = Arc::new(Mutex::new(Vec::new()));
    let mut explicit = make_batch();
    explicit
        .register_work_unit_with_context(
            Arc::new(TimeoutProbe {
                name: ArcIntern::from("probe-explicit"),
                seen: Arc::clone(&seen_explicit),
            }),
            WorkContext {
                timeout: Duration::from_secs(5),
                ..WorkContext::default()
            },
        )
        .unwrap();
    let explicit_summary = (&mut explicit).await;
    assert_eq!(explicit_summary.completed.len(), 1);
    assert_eq!(
        *seen_explicit.lock().unwrap(),
        vec![Duration::from_secs(5)],
        "explicit context is never overridden by the unit default"
    );
}
