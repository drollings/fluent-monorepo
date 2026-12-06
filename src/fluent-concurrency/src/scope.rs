//! Structured concurrency via `Scope` — all spawned tasks are joined or aborted on drop.
//! Capabilities are propagated to child tasks through a task-local.
//!
//! # Usage
//!
//! ```rust
//! use fluent_concurrency::scope::Scope;
//!
//! tokio::runtime::Builder::new_current_thread()
//!     .enable_all()
//!     .build()
//!     .expect("test runtime")
//!     .block_on(async {
//!         let mut scope = Scope::new();
//!         scope.spawn(async { /* work */ });
//!         // Option 1: explicit close
//!         scope.close().await;
//!
//!         // Option 2: defer guard — calls close_sync() on drop
//!         let mut scope = Scope::new();
//!         scope.spawn(async { /* work */ });
//!         let _guard = scope.defer();
//!         // _guard calls close_sync() on drop
//!     });
//! ```

use std::any::Any;
use std::future::Future;
use std::time::Duration;

use tokio::task::{AbortHandle, JoinError, JoinSet};

// The capability-gating task-local lives in `fluent-wvr` (the canonical home
// of the capability model). Re-exported here so `Scope`/`SupervisedBatch` propagation and
// the existing `crate::scope::CURRENT_CAPS` path keep working, and so both
// `fluent-concurrency` and `fluent-db` read the same variable.
use fluent_wvr::CapabilitySet;
pub use fluent_wvr::capability::CURRENT_CAPS;

/// Outcome of draining a `Scope`: tasks that ran to completion, tasks
/// aborted by the close, and the payloads of tasks that panicked.
#[derive(Debug, Default)]
pub struct ScopeCloseReport {
    /// Tasks that ran to completion before the drain finished.
    pub completed: usize,
    /// Tasks aborted by the close (never ran to completion, never panicked).
    pub cancelled: usize,
    /// Panic payloads of tasks that panicked, in drain order.
    pub panicked: Vec<String>,
}

/// Render a panic payload as text: `&str`/`String` verbatim, anything
/// else as a placeholder (the payload type is not observable).
fn panic_payload(payload: &(dyn Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        return s.to_string();
    }
    if let Some(s) = payload.downcast_ref::<String>() {
        return s.clone();
    }
    String::from("<non-string panic payload>")
}

/// Sort one joined task into its report bucket, logging panics with
/// payload through `tracing::error!` so failures never vanish silently.
fn record_outcome(result: Result<(), JoinError>, report: &mut ScopeCloseReport) {
    match result {
        Ok(()) => report.completed += 1,
        Err(e) if e.is_panic() => {
            let payload = panic_payload(&*e.into_panic());
            tracing::error!(payload = %payload, "scoped task panicked during close");
            report.panicked.push(payload);
        }
        Err(_) => report.cancelled += 1,
    }
}

/// Install `caps` around one future and return its output.
///
/// Bare-spawned workers see an empty task-local, so gated call sites must
/// ferry their set explicitly. This is the one helper for that ferry.
pub async fn scoped<Fut>(caps: CapabilitySet, fut: Fut) -> Fut::Output
where
    Fut: Future,
{
    CURRENT_CAPS.scope(caps, fut).await
}

/// Offload sync blocking work to the tokio blocking pool with caps.
///
/// Composes `spawn_blocking` with `sync_scope` so gated I/O inside `op`
/// sees the caller's set on every runtime flavor. Panics surface through
/// the handle, never swallowed.
pub fn spawn_gated_blocking<R, F>(caps: CapabilitySet, op: F) -> tokio::task::JoinHandle<R>
where
    R: Send + 'static,
    F: FnOnce() -> R + Send + 'static,
{
    tokio::task::spawn_blocking(move || CURRENT_CAPS.sync_scope(caps, op))
}

#[must_use = "Scopes must be explicitly closed with .close().await"]
/// Structured concurrency scope — all spawned tasks are joined or aborted on drop.
///
/// # Examples
///
/// ```no_run
/// use fluent_concurrency::scope::Scope;
///
/// # async fn example() {
/// let mut scope = Scope::new();
/// scope.spawn(async { /* background work */ });
/// scope.spawn(async { /* more work */ });
/// scope.close().await; // waits for all tasks to complete
/// # }
///
/// // Or use a defer guard for automatic cleanup:
/// # async fn example2() {
/// let mut scope = Scope::new();
/// scope.spawn(async { /* work */ });
/// let _guard = scope.defer(); // calls close_sync() on drop
/// # }
/// ```
pub struct Scope {
    tasks: JoinSet<()>,
    closed: bool,
}

impl Scope {
    pub fn new() -> Self {
        Self {
            tasks: JoinSet::new(),
            closed: false,
        }
    }

    /// Spawn a side-effect task inheriting the current capability set.
    ///
    /// `Output = ()` is intentional: `Scope` owns task lifetimes and reports
    /// completion counts, not values. For a single result use
    /// [`spawn_with_output`](Self::spawn_with_output); for N jobs with N
    /// results use a `ResultPool`; for ordered fallback use
    /// `first_accept_in_order`.
    pub fn spawn<F>(&mut self, future: F) -> AbortHandle
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let caps = CURRENT_CAPS.try_with(Clone::clone).unwrap_or_default();
        self.tasks.spawn(async move {
            CURRENT_CAPS.scope(caps, future).await;
        })
    }

    /// Spawn a task that produces one value, keeping `Scope` ownership.
    ///
    /// The value travels over a `oneshot`: `Ok(v)` when the task completes,
    /// `Err(RecvError)` when the scope aborts it before completion (same
    /// `cancelled` bucket `close` reports). The scope still counts the task
    /// in its drain report; the channel carries the value.
    pub fn spawn_with_output<F, T>(&mut self, future: F) -> tokio::sync::oneshot::Receiver<T>
    where
        F: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let caps = CURRENT_CAPS.try_with(Clone::clone).unwrap_or_default();
        self.tasks.spawn(async move {
            let out = CURRENT_CAPS.scope(caps, future).await;
            let _ = tx.send(out);
        });
        rx
    }

    /// Cancel-and-drain: aborts all tasks, then drains their handles into
    /// a report. Every spawned task is accounted for before this returns.
    /// Panicking tasks land in `report.panicked` (also logged with payload).
    ///
    /// This never waits for natural completion: a task that ignores
    /// cancellation is aborted, not joined. Close-family decision tree is
    /// `close` (default) vs `close_join` (wait, never abort) vs
    /// `close_sync` (Drop paths) vs `close_graceful[_on]` (bounded wait).
    pub async fn close(&mut self) -> ScopeCloseReport {
        self.closed = true;
        self.tasks.abort_all();
        let mut report = ScopeCloseReport::default();
        while let Some(result) = self.tasks.join_next().await {
            record_outcome(result, &mut report);
        }
        report
    }

    /// Join-and-drain: waits for every spawned task to finish on its own,
    /// then drains their handles into a report. Never aborts: a parked
    /// task parks this call too, so prefer `close` (cancel-and-drain) or
    /// `close_graceful` (bounded wait) when tasks may not finish.
    pub async fn close_join(&mut self) -> ScopeCloseReport {
        self.closed = true;
        let mut report = ScopeCloseReport::default();
        while let Some(result) = self.tasks.join_next().await {
            record_outcome(result, &mut report);
        }
        report
    }

    /// Abort-and-detach for `Drop` paths (no drain, no report): aborts all
    /// tasks, then drops the set so no task makes progress past its yield.
    ///
    /// Panic-unobservable by construction: dropping the set never joins,
    /// so child `JoinError`s (including panics) cannot be observed here.
    /// Prefer `close().await` in all new code; use this when `Drop` must
    /// cancel spawned tasks without blocking, e.g. in `ScopeGuard::drop`
    /// where the async `close().await` would require a separate spawned
    /// task that itself could be aborted if the runtime drops.
    ///
    /// We do not block on the active runtime to wait for the aborts to
    /// settle — `block_on` from within a runtime is undefined behavior,
    /// and `block_in_place` requires a multi-thread runtime. The
    /// `abort_all` + drop of the `JoinSet` is the strongest synchronous
    /// guarantee we can give.
    pub fn close_sync(&mut self) {
        self.closed = true;
        self.tasks.abort_all();
        // Dropping the JoinSet also aborts any tasks still in flight.
        self.tasks = tokio::task::JoinSet::new();
    }

    /// Never-panicking abandon: abort without drain or report.
    /// Use in `Drop` paths where `close` cannot run.
    #[deprecated(note = "use `close_sync`")]
    pub fn close_abandon(&mut self) {
        self.close_sync();
    }

    /// Gracefully shuts down: waits up to `timeout` for tasks to complete,
    /// then aborts any remaining tasks. Returns the same drain report as
    /// `close`, covering both the graceful window and the abort sweep.
    /// A grace deadline never preempts a blocking body: abort is
    /// cooperative, so a thread blocked outside an await point runs on.
    pub async fn close_graceful(&mut self, timeout: Duration) -> ScopeCloseReport {
        self.closed = true;
        let mut report = ScopeCloseReport::default();
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if self.tasks.is_empty() {
                break;
            }
            match tokio::time::timeout_at(deadline, self.tasks.join_next()).await {
                Ok(Some(result)) => record_outcome(result, &mut report),
                Ok(None) => break,
                Err(_) => {
                    // Timeout expired — abort remaining tasks, then drain
                    // the sweep into the same report.
                    self.tasks.abort_all();
                    while let Some(result) = self.tasks.join_next().await {
                        record_outcome(result, &mut report);
                    }
                    break;
                }
            }
        }
        report
    }

    /// Runtime-paced graceful shutdown: the drain races task progress
    /// against one pinned `WvrRuntime::sleep` for the whole timeout — never
    /// wall-clock polling. New code prefers this; `close_graceful` stays for
    /// call sites without a runtime handle. Abort-and-join after the
    /// deadline, same as `close`.
    pub async fn close_graceful_on(
        &mut self,
        timeout: Duration,
        runtime: &std::sync::Arc<dyn fluent_wvr::WvrRuntime>,
    ) -> ScopeCloseReport {
        self.closed = true;
        let mut report = ScopeCloseReport::default();
        if self.tasks.is_empty() {
            return report;
        }
        let deadline = runtime.sleep(timeout);
        // Pin the single sleep outside the loop: one timer for the whole
        // grace window, fired by the injected clock (virtual time applies).
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                result = self.tasks.join_next() => match result {
                    Some(value) => {
                        record_outcome(value, &mut report);
                        if self.tasks.is_empty() {
                            break;
                        }
                    }
                    None => break,
                },
                () = &mut deadline => {
                    self.tasks.abort_all();
                    while let Some(result) = self.tasks.join_next().await {
                        record_outcome(result, &mut report);
                    }
                    break;
                }
            }
        }
        report
    }

    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    /// Returns a `ScopeGuard` that will call `close_sync()` on drop.
    ///
    /// Prefer `close().await` in new code: the guard exists for scopes
    /// that must be cleaned up from `Drop`, where awaiting is impossible.
    ///
    /// This is the ergonomic alternative to manually calling `close().await`.
    /// The guard calls `close_sync()` synchronously because spawning an async
    /// close task would create a fire-and-forget task that could itself be
    /// aborted if the runtime drops.
    pub fn defer(&mut self) -> ScopeGuard<'_> {
        ScopeGuard { scope: self }
    }
}

impl Default for Scope {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        if !self.closed {
            self.tasks.abort_all();
            if std::thread::panicking() {
                // During panic unwind a secondary panic would abort the process.
                // Log the violation and let the original panic propagate.
                tracing::error!(
                    "Scope dropped without calling .close().await during panic unwind; \
                     all tasks were aborted"
                );
            } else {
                panic!(
                    "Scope dropped without calling .close().await — \
                     all tasks were aborted. This is a structured concurrency violation. \
                     Call scope.close().await before dropping, or use scope.defer()."
                );
            }
        }
    }
}

/// RAII guard returned by `Scope::defer()`. Calls `close_sync()` on drop.
/// If the guard is dropped during a panic unwind, it falls back to
/// `abort_all()` (best-effort).
///
/// # Example
///
/// ```rust
/// use fluent_concurrency::scope::Scope;
///
/// tokio::runtime::Builder::new_current_thread()
///     .enable_all()
///     .build()
///     .expect("test runtime")
///     .block_on(async {
///         let mut scope = Scope::new();
///         scope.spawn(async { /* work */ });
///         let _guard = scope.defer();
///         // When _guard drops, scope is closed automatically.
///     });
/// ```
pub struct ScopeGuard<'a> {
    scope: &'a mut Scope,
}

impl ScopeGuard<'_> {
    /// Returns a reference to the underlying scope for additional operations.
    pub fn scope(&mut self) -> &mut Scope {
        self.scope
    }
}

impl Drop for ScopeGuard<'_> {
    fn drop(&mut self) {
        if self.scope.closed {
            return;
        }
        // Close the scope synchronously: abort all tasks and drive the
        // JoinSet to completion on the current runtime (if any). This
        // avoids the fire-and-forget spawned task that could itself be
        // aborted if the runtime drops before it completes.
        //
        // During a panic unwind, fall back to abort_all only — `block_on`
        // inside a Drop during panic is unsafe and may deadlock.
        if std::thread::panicking() {
            self.scope.closed = true;
            self.scope.tasks.abort_all();
            tracing::error!(
                "ScopeGuard dropped during panic unwind; \
                 tasks were aborted without waiting for join"
            );
            return;
        }
        self.scope.close_sync();
    }
}

#[cfg(test)]
#[path = "../tests/blocking.rs"]
mod blocking_tests;
