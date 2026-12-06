//! Retry and backoff primitives — the single source of truth for the
//! jittered-exponential backoff schedule used across the workspace.
//!
//! Consumers: `RetryBackend` (fluent-router), `SupervisedBatch`
//! (fluent-concurrency), and `fluent_wvr::retry_call` (the synchronous
//! counterpart for non-async callers). The `async` loop below is the
//! transport-retry helper; corrective re-prompting (e.g. `RetryClassifier`)
//! is a distinct concern and does not use this module.
//!
//! `run_with_budget` is the multi-consumer whole-call timeout (orator-cli,
//! orator-voice, the internal watchdog): kept, contract documented on the fn.
//!
//! ## Abort-aware verdict loops: composition recipe (not a driver)
//!
//! The supervised reconnect loop and the repair loop share one shape —
//! loop-top abort check, attempt, verdict classification, scheduled sleep
//! — around the SAME schedules below, but their interleavings are
//! irreducibly different and must NOT be unified into one driver:
//!
//! - Sleep racing: the reconnect loop races every backoff sleep against
//!   the abort signal (abort latency is one poll); the repair loop sleeps
//!   unraced and observes cancellation at the loop top, with the pool
//!   boundary dropping in-flight handlers. Racing the repair sleep would
//!   change its `Deferred` reports; unracing the reconnect sleep would
//!   stall aborts for a full backoff.
//! - Attempt racing: the reconnect loop races `connect` against abort (a
//!   dial may hang); the repair attempt runs unraced under its pool.
//! - Verdict taxonomies stay at their layers: both classify through
//!   per-type `is_retryable` mappings and sleep [`backoff_ms`] /
//!   [`capped_exp_backoff_ms`], never through a shared enum — an enum
//!   would add a mapping layer while deleting no arm (the repair
//!   statuses are report outputs; the reconnect arms carry breaker
//!   side-effects).
//!
//! Compose in this order: check the abort flag before every attempt;
//! classify the error through the error type's own `is_retryable`;
//! sleep the shared schedule for the failure count (raced against abort
//! only where the loop's abort-latency contract requires it):
//!
//! ```rust
//! use common_core::retry::backoff_ms;
//! use std::sync::atomic::{AtomicBool, Ordering};
//! use std::time::Duration;
//! use std::vec::IntoIter;
//!
//! /// One abort-aware verdict loop over a scripted site: loop-top abort
//! /// check, attempt, retryable verdicts sleep the shared schedule raced
//! /// against the abort signal, anything else stops with its reason.
//! async fn drive(
//!     stop: &AtomicBool,
//!     wake: &tokio::sync::Notify,
//!     script: &mut IntoIter<bool>,
//!     sleeps: &mut Vec<u64>,
//! ) -> &'static str {
//!     let mut failures = 0u32;
//!     loop {
//!         if stop.load(Ordering::SeqCst) {
//!             return "aborted";
//!         }
//!         if script.next().expect("scripted attempt") {
//!             return "done";
//!         }
//!         failures += 1;
//!         let delay = backoff_ms(1, failures, 0);
//!         sleeps.push(delay);
//!         tokio::select! {
//!             () = tokio::time::sleep(Duration::from_millis(delay)) => {},
//!             () = wake.notified() => return "aborted",
//!         }
//!     }
//! }
//!
//! #[tokio::main]
//! async fn main() {
//!     let stop = AtomicBool::new(false);
//!     let wake = tokio::sync::Notify::new();
//!     let mut script = vec![false, false, true].into_iter();
//!     let mut sleeps = Vec::new();
//!     assert_eq!(drive(&stop, &wake, &mut script, &mut sleeps).await, "done");
//!     assert_eq!(sleeps, vec![1, 2]);
//!
//!     // A pre-fired abort starts no attempt and sleeps nothing.
//!     stop.store(true, Ordering::SeqCst);
//!     let mut script = vec![false].into_iter();
//!     let mut sleeps: Vec<u64> = Vec::new();
//!     assert_eq!(drive(&stop, &wake, &mut script, &mut sleeps).await, "aborted");
//!     assert_eq!(sleeps, Vec::<u64>::new());
//! }
//! ```

#[cfg(feature = "async-runtime")]
use std::future::Future;
use std::time::Duration;

/// Compute the jittered-exponential backoff delay for a given attempt.
///
/// Delay: `base_ms * 2^(attempt-1)` plus a jitter in
/// `0..=base_ms*jitter_pct/100`. `jitter_pct` is clamped to 0–100.
/// `attempt` is 1-based: the first retry (`attempt = 1`) sleeps `≈ base_ms`,
/// the second `≈ 2*base_ms`, the third `≈ 4*base_ms`, and so on.
pub fn backoff_ms(base_ms: u64, attempt: u32, jitter_pct: u32) -> u64 {
    let exponent = attempt.saturating_sub(1).min(63);
    let exp = base_ms.saturating_mul(1u64 << exponent);
    let pct = jitter_pct.min(100);
    let jitter_max = base_ms.saturating_mul(u64::from(pct)) / 100;
    let jitter = if jitter_max > 0 {
        fastrand::u64(0..=jitter_max)
    } else {
        0
    };
    exp.saturating_add(jitter)
}

/// Retry an async operation with jittered-exponential backoff.
///
/// Runs `op` up to `max_attempts` times (must be ≥ 1). A non-retryable
/// error (per `is_retryable`) short-circuits immediately; a retryable
/// error sleeps `backoff_ms(base_ms, attempt, jitter_pct)` before the
/// next attempt. On exhaustion, the last error is returned.
#[cfg(feature = "async-runtime")]
pub async fn retry_async<F, Fut, T, E>(
    max_attempts: u32,
    base_ms: u64,
    jitter_pct: u32,
    is_retryable: impl Fn(&E) -> bool,
    op: F,
) -> Result<T, E>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, E>>,
{
    retry_async_with_sleep(
        max_attempts,
        base_ms,
        jitter_pct,
        is_retryable,
        tokio::time::sleep,
        op,
    )
    .await
}

/// Retry with an injected sleep: the same jittered-exponential loop as
/// [`retry_async`], but backoff sleeps run through `sleep`, so runtimes
/// with virtual time (e.g. `TestRuntime`) drive retries deterministically
/// instead of parking on the wall clock.
#[cfg(feature = "async-runtime")]
pub async fn retry_async_with_sleep<F, Fut, S, SFut, T, E>(
    max_attempts: u32,
    base_ms: u64,
    jitter_pct: u32,
    is_retryable: impl Fn(&E) -> bool,
    mut sleep: S,
    mut op: F,
) -> Result<T, E>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, E>>,
    S: FnMut(Duration) -> SFut,
    SFut: Future<Output = ()>,
{
    assert!(max_attempts >= 1);
    let mut attempt = 0u32;
    loop {
        attempt += 1;
        match op().await {
            Ok(value) => return Ok(value),
            Err(e) => {
                if attempt >= max_attempts || !is_retryable(&e) {
                    return Err(e);
                }
                let delay = backoff_ms(base_ms, attempt, jitter_pct);
                sleep(Duration::from_millis(delay)).await;
            }
        }
    }
}

/// Verdict on one attempt value: accept it, retry with another attempt,
/// or stop without accepting (retrying is pointless, e.g. the input is
/// unchanged). `Stop` settles the walk; it is not an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The value stands; the walk ends with it.
    Accept,
    /// The value is unusable; spend another attempt on a fresh value.
    Retry,
    /// The value is unusable and another attempt cannot help; settle now.
    Stop,
}

/// Outcome of a [`retry_until_sync`] walk: the accepted value, the
/// settled value (stopped early or budget exhausted), or the terminal error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttemptOutcome<T, E> {
    /// A value judged `Accept` within the attempt budget.
    Accepted(T),
    /// A value judged `Stop`, or the last value when the budget ran out.
    Settled(T),
    /// A non-retryable error, or the last error when the budget ran out.
    Failed(E),
}

/// Retry a blocking operation until its value is accepted.
///
/// Verdict walk with the attempt budget and backoff math shared by the
/// async retry drivers: each `Ok` value goes through `judge` (`Accept`
/// returns it, `Stop` settles with it, `Retry` spends another
/// attempt); each `Err` goes through `is_retryable`. Unsuccessful
/// attempts sleep `backoff_ms(base_ms, attempt, jitter_pct)` first —
/// pass zero base and jitter for a latency-sensitive walk with no
/// inter-attempt sleep. On exhaustion the last value settles or the
/// last error fails. Explicitly blocking — never call it from a
/// `WvrWorkUnit::execute` body.
pub fn retry_until_sync<V, E>(
    max_attempts: u32,
    base_ms: u64,
    jitter_pct: u32,
    is_retryable: impl Fn(&E) -> bool,
    mut judge: impl FnMut(&V) -> Verdict,
    mut op: impl FnMut() -> Result<V, E>,
) -> AttemptOutcome<V, E> {
    assert!(max_attempts >= 1);
    let mut attempt = 0u32;
    loop {
        attempt += 1;
        match op() {
            Ok(value) => match judge(&value) {
                Verdict::Accept => return AttemptOutcome::Accepted(value),
                Verdict::Stop => return AttemptOutcome::Settled(value),
                Verdict::Retry => {
                    if attempt >= max_attempts {
                        return AttemptOutcome::Settled(value);
                    }
                    let delay = backoff_ms(base_ms, attempt, jitter_pct);
                    std::thread::sleep(Duration::from_millis(delay));
                }
            },
            Err(e) => {
                if attempt >= max_attempts || !is_retryable(&e) {
                    return AttemptOutcome::Failed(e);
                }
                let delay = backoff_ms(base_ms, attempt, jitter_pct);
                std::thread::sleep(Duration::from_millis(delay));
            }
        }
    }
}
/// Retryable classification shared by transport-retry loops.
///
/// Pure predicate: transport failures opt in, permanent rejections stay out.
/// Error types keep their inherent `is_retryable` and delegate this impl to it.
pub trait Retryable {
    /// True when the error is transient and a retry may help.
    fn is_retryable(&self) -> bool;
}

/// Retry an async operation using the error's [`Retryable`] impl.
///
/// Thin delegate over [`retry_async`]: same schedule, same short-circuit.
#[cfg(feature = "async-runtime")]
pub async fn retry_with_retryable<F, Fut, T, E>(
    max_attempts: u32,
    base_ms: u64,
    jitter_pct: u32,
    op: F,
) -> Result<T, E>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, E>>,
    E: Retryable,
{
    retry_async(max_attempts, base_ms, jitter_pct, E::is_retryable, op).await
}

/// Compute a capped linear backoff: `base_ms * min(failures + 1, cap)`.
///
/// With `base=5s, cap=12` the schedule is 5, 10, 15, …, 60s — it grows
/// arithmetically (unlike [`backoff_ms`]'s exponential growth) and clamps at
/// `cap` times the base. `failures` is the count of consecutive failures so
/// far (0 = healthy → returns `base_ms`). This is the schedule used by the
/// residency / bootstrap / supervise poll loops.
pub fn capped_backoff_ms(base_ms: u64, failures: u32, cap: u32) -> u64 {
    base_ms.saturating_mul(u64::from(failures.saturating_add(1).min(cap)))
}

/// Compute a capped exponential backoff: `base_ms * 2^min(failures, max_shift)`.
///
/// The no-jitter capped-exponential shape. With `base_ms=1000,
/// max_shift=6` the schedule is 1, 2, 4, …, 64s — the supervisor restart
/// cadence, where jitter would change restart timing. `failures` is the
/// count of consecutive failures so far (0 = first failure → `base_ms`).
/// The shift is clamped to 63 and the multiply saturates, so arbitrarily
/// large inputs can neither panic nor overflow. Do NOT add jitter here;
/// jittered callers use [`backoff_ms`].
pub fn capped_exp_backoff_ms(base_ms: u64, failures: u32, max_shift: u32) -> u64 {
    let shift = failures.min(max_shift).min(63);
    base_ms.saturating_mul(1u64 << shift)
}

/// Outcome of a [`PollWithBackoff`] run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PollResult {
    /// `tick()` returned `true` before exhausting the failure budget.
    Ready,
    /// `tick()` never returned `true` before `max_failures` was exceeded.
    Exhausted { failures: u32 },
}

/// A poll-until-condition loop with capped linear backoff between ticks.
///
/// (Async-runtime feature: the driver is async.)
///
/// Runs `tick` immediately; when it returns `true` the loop stops with
/// [`PollResult::Ready`]. Otherwise the failure count is incremented, the
/// loop sleeps `capped_backoff_ms(base, failures, cap)`, and `tick` is tried
/// again. With no `max_failures` the loop runs forever (a supervised
/// forever-task); with a `max_failures` budget it gives up with
/// [`PollResult::Exhausted`]. The caller maps the outcome to its own
/// terminal error (residency log-and-continue vs bootstrap give-up).
#[cfg(feature = "async-runtime")]
pub struct PollWithBackoff {
    base: Duration,
    cap: u32,
    max_failures: Option<u32>,
}

#[cfg(feature = "async-runtime")]
impl PollWithBackoff {
    /// Build a poll loop with `base` interval and a `cap`-times-base ceiling.
    pub fn new(base: Duration, cap: u32) -> Self {
        Self {
            base,
            cap,
            max_failures: None,
        }
    }

    /// Bound the loop: give up after `max` consecutive failed ticks. The
    /// first tick is attempt 1, so `max_failures` is the number of `false`
    /// ticks tolerated before [`PollResult::Exhausted`].
    #[must_use]
    pub fn with_max_failures(self, max: u32) -> Self {
        Self {
            max_failures: Some(max),
            ..self
        }
    }

    /// Poll until `tick()` returns `true`. The tick is an async closure so
    /// (async-runtime feature)
    /// pollers that need to `await` (reconcile, `/health`, a residency cycle)
    /// can be expressed directly; it stays monomorphized (no trait object).
    #[cfg(feature = "async-runtime")]
    pub async fn run<F, Fut>(&self, mut tick: F) -> PollResult
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = bool>,
    {
        if tick().await {
            return PollResult::Ready;
        }
        let mut failures = 0u32;
        loop {
            failures += 1;
            if let Some(max) = self.max_failures
                && failures > max
            {
                return PollResult::Exhausted { failures };
            }
            let delay = capped_backoff_ms(self.base.as_millis() as u64, failures, self.cap);
            tokio::time::sleep(Duration::from_millis(delay)).await;
            if tick().await {
                return PollResult::Ready;
            }
        }
    }
}

/// Marker for a [`run_with_budget`] timeout: which op and how long the
/// caller waited. Data only — the caller formats its own refusal line
/// (domain prefixes like `orator: ` stay at the call site, never here).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetExceeded {
    label: String,
    budget_secs: u64,
}

impl BudgetExceeded {
    /// Caller-supplied op label.
    #[must_use]
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Whole seconds the caller waited (mirrors `Duration::as_secs`).
    #[must_use]
    pub fn budget_secs(&self) -> u64 {
        self.budget_secs
    }
}

/// Run `op` to completion on a worker thread, waiting at most `budget`.
///
/// The caller never blocks past the deadline: a slow operation reports
/// [`BudgetExceeded`] while its worker runs to completion detached (no
/// thread accumulates — at most one stray per timed-out call, reaped by
/// process exit at the latest). A completed `op` passes through
/// untouched (`Ok(Ok(_))` or `Ok(Err(_))` — the caller's own errors are
/// never rewritten as timeouts). A panicking `op` disconnects the
/// handoff channel and surfaces as [`BudgetExceeded`], never as a
/// propagated panic — there is no panic propagation across the worker
/// boundary by design (see `orator_budgeted_contract`).
pub fn run_with_budget<T, E>(
    label: &str,
    budget: Duration,
    op: impl FnOnce() -> Result<T, E> + Send + 'static,
) -> Result<Result<T, E>, BudgetExceeded>
where
    T: Send + 'static,
    E: Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::sync_channel::<Result<T, E>>(1);
    std::thread::spawn(move || {
        let _ = tx.send(op());
    });
    match rx.recv_timeout(budget) {
        Ok(outcome) => Ok(outcome),
        Err(_) => Err(BudgetExceeded {
            label: label.to_string(),
            budget_secs: budget.as_secs(),
        }),
    }
}
