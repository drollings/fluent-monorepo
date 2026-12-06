//! Detached shadow bridge: bounded queue, per-call timeout, panic-proof
//! driver, bounded shutdown — zero caller impact when the shadow path
//! errors, hangs, or panics.
//!
//! Construct where a runtime lives; `submit` is then sync-callable from
//! anywhere (it never blocks — a full queue drops with a visible counter).
//!
//! The driver runs on the [`fluent_wvr::WvrRuntime`] seam with the shared
//! [`fluent_concurrency::pool::Queue`] as its bound (fail-fast `push`
//! is the drop signal), not on a private channel: the queue primitive
//! stays the single bounded-handoff home, and `TestRuntime` substitutes
//! for deterministic tests. `submit` awaits no handler result — a pool
//! `submit` would block the caller until the job completes, which is
//! the wrong semantics for fire-and-forget shadow work.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use fluent_concurrency::pool::Queue;
use fluent_wvr::WvrRuntime;

/// Deferred shadow work: identifiers for logs plus the async closure.
pub struct ShadowJob {
    /// Decision point, for logs.
    pub point: String,
    /// Question id, for logs (identifiers only — never raw state).
    pub question_id: String,
    pub question_version: u64,
    work: ShadowWork,
}

/// `ShadowWork`: boxed one-shot shadow closure.
pub type ShadowWork =
    Box<dyn FnOnce() -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> + Send>;

impl ShadowJob {
    /// One job: log identifiers plus the work to run detached.
    #[must_use]
    pub fn new(
        point: String,
        question_id: String,
        question_version: u64,
        work: impl FnOnce() -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> + Send + 'static,
    ) -> Self {
        Self {
            point,
            question_id,
            question_version,
            work: Box::new(work),
        }
    }
}

impl std::fmt::Debug for ShadowJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShadowJob")
            .field("point", &self.point)
            .field("question_id", &self.question_id)
            .field("question_version", &self.question_version)
            .field("work", &"<shadow closure>")
            .finish()
    }
}

#[derive(Default)]
struct BridgeCounters {
    dropped: AtomicU64,
    completed: AtomicU64,
    errors: AtomicU64,
    timeouts: AtomicU64,
    panics: AtomicU64,
    in_flight: AtomicU64,
}

/// Bounded detached executor for shadow work. Drop/abandon safety: dropping
/// the bridge aborts the driver (no zombie); prefer `shutdown` for a
/// bounded flush on short-lived processes.
///
/// ```rust,no_run
/// use fluent_llm::decision::{ShadowBridge, ShadowJob};
/// use fluent_llm::client::block_on;
///
/// let mut bridge = ShadowBridge::new(64, std::time::Duration::from_secs(1));
/// assert!(bridge.submit(ShadowJob::new(
///     "intent".to_string(),
///     "q1".to_string(),
///     1,
///     || Box::pin(async { Ok(()) }),
/// )));
/// assert!(block_on(bridge.shutdown(std::time::Duration::from_secs(5))));
/// assert_eq!(bridge.completed_count(), 1);
/// ```
pub struct ShadowBridge {
    queue: Option<Arc<Queue<ShadowJob>>>,
    driver: Option<tokio::task::JoinHandle<()>>,
    runtime: Arc<dyn WvrRuntime>,
    counters: Arc<BridgeCounters>,
}

/// [`ShutdownOutcome`]: outcome of a bounded `shutdown_detailed`: whether the driver flushed
/// in time plus how many queued jobs were discarded on timeout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShutdownOutcome {
    /// True when the driver flushed within the bound.
    pub flushed: bool,
    /// Queued jobs remaining when the bound expired (0 on flush).
    /// Discarded via driver abort — never silently detached.
    pub discarded: usize,
}

impl ShadowBridge {
    /// Spawn the driver on the current runtime: `capacity` queued jobs,
    /// `timeout` per job. Panics without an active runtime.
    #[must_use]
    pub fn new(capacity: usize, timeout: Duration) -> Self {
        Self::with_runtime(fluent_concurrency::tokio_runtime(), capacity, timeout)
    }

    /// Checked constructor: `Err` on zero capacity instead of clamping.
    /// Prefer this in new code; [`with_runtime`](Self::with_runtime) keeps
    /// the historical `max(1)` clamp for backward compatibility.
    pub fn try_with_runtime(
        runtime: Arc<dyn WvrRuntime>,
        capacity: usize,
        timeout: Duration,
    ) -> Result<Self, String> {
        if capacity == 0 {
            return Err("shadow bridge capacity must be >= 1".to_string());
        }
        Ok(Self::with_runtime(runtime, capacity, timeout))
    }

    /// [`new`](Self::new) with an explicit runtime: the driver spawns and
    /// the per-job/shutdown bounds tick through the seam, so tests inject
    /// `TestRuntime` instead of needing a live clock.
    #[must_use]
    pub fn with_runtime(runtime: Arc<dyn WvrRuntime>, capacity: usize, timeout: Duration) -> Self {
        let queue = Arc::new(
            Queue::<ShadowJob>::new(capacity.max(1)).unwrap_or_else(|refused| panic!("{refused}")),
        );
        let counters = Arc::new(BridgeCounters::default());
        let worker_queue = Arc::clone(&queue);
        let worker_counters = Arc::clone(&counters);
        let worker_runtime = Arc::clone(&runtime);
        let worker_timeout = timeout;
        let driver = runtime.spawn(Box::pin(async move {
            while let Some(job) = worker_queue.pop().await {
                worker_counters.in_flight.fetch_add(1, Ordering::Relaxed);
                let timer = worker_runtime.sleep(worker_timeout);
                // Contain the entire operation: factory invocation AND
                // future polling. A panic guard around only the returned
                // future misses a panic while constructing it (killing
                // the driver); both are caught here and counted as a
                // panic while the driver survives for subsequent jobs.
                let work = async move {
                    let Ok(future) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (job.work)()))
                    else {
                        // Factory panicked: counted below like a
                        // future panic, never a dead driver.
                        return Err(());
                    };
                    match futures_util::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(
                        future,
                    ))
                    .await
                    {
                        Ok(Ok(())) => Ok(Ok(())),
                        Ok(Err(_)) => Ok(Err(())),
                        Err(_) => Err(()),
                    }
                };
                futures_util::pin_mut!(work, timer);
                match futures_util::future::select(work, timer).await {
                    futures_util::future::Either::Left((Ok(Ok(())), _)) => {
                        worker_counters.completed.fetch_add(1, Ordering::Relaxed);
                    }
                    futures_util::future::Either::Left((Ok(Err(())), _)) => {
                        worker_counters.errors.fetch_add(1, Ordering::Relaxed);
                    }
                    // Panicked in factory or future (driver survives).
                    futures_util::future::Either::Left((Err(()), _)) => {
                        worker_counters.panics.fetch_add(1, Ordering::Relaxed);
                    }
                    // Hung past the per-call timeout.
                    futures_util::future::Either::Right(_) => {
                        worker_counters.timeouts.fetch_add(1, Ordering::Relaxed);
                    }
                }
                worker_counters.in_flight.fetch_sub(1, Ordering::Relaxed);
            }
        }));
        Self {
            queue: Some(queue),
            driver: Some(driver),
            runtime,
            counters,
        }
    }

    /// Submit without blocking: `false` (and a drop count) when full.
    #[must_use]
    pub fn submit(&self, job: ShadowJob) -> bool {
        if let Some(queue) = self.queue.as_ref()
            && queue.push(job).is_ok()
        {
            return true;
        }
        self.counters.dropped.fetch_add(1, Ordering::Relaxed);
        false
    }

    /// Flush with a bound: closes the queue, awaits the driver up to
    /// `timeout`. `false` aborts the driver and reports the remainder via
    /// [`shutdown_detailed`](Self::shutdown_detailed).
    pub async fn shutdown(&mut self, timeout: Duration) -> bool {
        self.shutdown_detailed(timeout).await.flushed
    }

    /// Flush with accounting: closes the queue, awaits the driver up to
    /// `timeout`. On timeout aborts the driver (no detached zombie) and
    /// reports remaining queued plus in-flight jobs as `discarded` —
    /// undrained jobs are visible instead of vanishing without a counter.
    pub async fn shutdown_detailed(&mut self, timeout: Duration) -> ShutdownOutcome {
        let closed = self.queue.take();
        let counters = Arc::clone(&self.counters);
        if let Some(q) = closed.as_ref() {
            q.close();
        }
        match self.driver.take() {
            None => ShutdownOutcome {
                flushed: true,
                discarded: 0,
            },
            Some(mut driver) => {
                let timer = self.runtime.sleep(timeout);
                futures_util::pin_mut!(timer);
                // `&mut driver` is the join future; on timeout `driver`
                // is still owned here so it can be aborted.
                match futures_util::future::select(&mut driver, timer).await {
                    futures_util::future::Either::Left(_) => ShutdownOutcome {
                        flushed: true,
                        discarded: 0,
                    },
                    futures_util::future::Either::Right(_) => {
                        let queued = closed.as_ref().map_or(0, |q| q.len());
                        let in_flight = counters.in_flight.load(Ordering::Relaxed) as usize;
                        let discarded = queued.saturating_add(in_flight);
                        counters
                            .dropped
                            .fetch_add(discarded as u64, Ordering::Relaxed);
                        driver.abort();
                        ShutdownOutcome {
                            flushed: false,
                            discarded,
                        }
                    }
                }
            }
        }
    }

    /// Sync `shutdown` for non-async exits via the canonical bridge.
    #[must_use]
    pub fn shutdown_blocking(&mut self, timeout: Duration) -> bool {
        common_core::runtime::block_on(self.shutdown(timeout))
    }

    /// Jobs dropped on a full (or closed) queue.
    #[must_use]
    pub fn dropped_count(&self) -> u64 {
        self.counters.dropped.load(Ordering::Relaxed)
    }

    /// Jobs completed cleanly.
    #[must_use]
    pub fn completed_count(&self) -> u64 {
        self.counters.completed.load(Ordering::Relaxed)
    }

    /// Jobs that returned `Err`.
    #[must_use]
    pub fn error_count(&self) -> u64 {
        self.counters.errors.load(Ordering::Relaxed)
    }

    /// Jobs that exceeded the per-call timeout.
    #[must_use]
    pub fn timeout_count(&self) -> u64 {
        self.counters.timeouts.load(Ordering::Relaxed)
    }

    /// Jobs that panicked (driver survived).
    #[must_use]
    pub fn panic_count(&self) -> u64 {
        self.counters.panics.load(Ordering::Relaxed)
    }
}

impl Drop for ShadowBridge {
    fn drop(&mut self) {
        // Abandoned bridge: abort the driver rather than leak a zombie.
        // Prefer `shutdown` for a bounded flush.
        if let Some(driver) = self.driver.take() {
            driver.abort();
        }
    }
}

/// One offline replay item: identifiers plus the spec to judge with. Raw
/// state arrives via the provider callback, never via logs.
#[derive(Debug, Clone)]
pub struct ReplayItem {
    pub point: String,
    pub question_id: String,
    pub spec: crate::decision::QuestionSpec,
    pub question: String,
    pub expected_label: Option<String>,
}

/// One replay outcome (`ReplayOutcome`): identifiers plus the verdict against expectation.
/// Carries no state bytes by construction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayOutcome {
    pub question_id: String,
    pub label: Option<String>,
    pub matched: Option<bool>,
}

/// Replay logged identifiers offline: fetch each state through `provider`
/// (missing state skips without sending), judge through `client` (backend
/// aware, redaction applied), and compare against expected labels.
///
/// ```rust
/// use fluent_llm::client::{block_on, LlmClient};
/// use fluent_llm::decision::{replay_shadow_log, ReplayItem, QuestionSpec};
///
/// # let client = LlmClient::new("http://127.0.0.1:9", "stub");
/// # let spec = QuestionSpec::new()
/// #     .id("q".to_string()).version(1).kind("noul".to_string())
/// #     .prompt_template("True?".to_string()).options_csv("Yes,No".to_string())
/// #     .act_threshold(0.9).review_threshold(0.7)
/// #     .timeout_ms(1000).cacheable(false).build();
/// let items = vec![ReplayItem {
///     point: "sufficiency".to_string(),
///     question_id: "q1".to_string(),
///     spec,
///     question: "enough?".to_string(),
///     expected_label: None,
/// }];
/// let outcomes = block_on(replay_shadow_log(&client, items, &|_| None));
/// assert_eq!(outcomes.len(), 1);
/// ```
pub async fn replay_shadow_log(
    client: &crate::client::LlmClient,
    items: Vec<ReplayItem>,
    provide_state: &dyn Fn(&str) -> Option<String>,
) -> Vec<ReplayOutcome> {
    let mut outcomes = Vec::with_capacity(items.len());
    for item in items {
        let Some(state) = provide_state(&item.question_id) else {
            outcomes.push(ReplayOutcome {
                question_id: item.question_id,
                label: None,
                matched: None,
            });
            continue;
        };
        let question = crate::decision::Question {
            spec: &item.spec,
            state: &state,
            question: &item.question,
        };
        match client.decide_async(&question).await {
            Ok(decision) => outcomes.push(ReplayOutcome {
                question_id: item.question_id,
                matched: item.expected_label.as_ref().map(|e| e == &decision.label),
                label: Some(decision.label),
            }),
            Err(_) => outcomes.push(ReplayOutcome {
                question_id: item.question_id,
                label: None,
                matched: None,
            }),
        }
    }
    outcomes
}
