//! Supervised batch runner with async retry, dependency cancellation, and timeout.
//! A `SupervisedBatch` manages a group of `WvrWorkUnit` tasks and propagates cancellation
//! across dependent tasks when a prerequisite fails.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use fluent_dag::dep_graph::DependencyGraph;
use fluent_wvr::WvrRuntime;
use fluent_wvr::prelude::*;
use internment::ArcIntern;
use thiserror::Error;
use tokio::task::JoinSet;

/// Events emitted by tasks running inside a `SupervisedBatch`.
#[derive(Debug, Clone)]
pub enum SupervisedBatchEvent {
    /// The unit ran to a normal `Ok` return — execution status only, not
    /// task-value verdict (see `WorkOutput::is_accept`): an
    /// `Ok(WorkOutput::fail(..))` lands here, never in `Failed`.
    Completed {
        name: ArcIntern<str>,
        output: WorkOutput,
    },
    Panicked {
        name: ArcIntern<str>,
        info: String,
    },
    Failed {
        name: ArcIntern<str>,
        error: WorkError,
    },
    Cancelled {
        name: ArcIntern<str>,
        reason: CancelReason,
    },
}

/// Best-effort message from a panic payload: `String`/`&str` payloads render
/// directly, anything else keeps a static marker so the event still records
/// that a panic (not a cancellation) ended the task.
fn panic_payload_message(payload: Box<dyn std::any::Any + Send + 'static>) -> String {
    payload
        .downcast::<String>()
        .map(|s| *s)
        .or_else(|payload| payload.downcast::<&str>().map(|s| (*s).to_string()))
        .unwrap_or_else(|_| "task panicked (non-string payload)".to_string())
}

/// Reasons why a supervised-batch task was cancelled.
#[derive(Debug, Clone)]
pub enum CancelReason {
    Timeout,
    DependencyFailed,
    Aborted,
}

/// Spawn discipline for a `SupervisedBatch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExecutionOrder {
    /// Spawn every unit at registration; a failure reactively cancels
    /// running dependents. This is the historical behavior.
    #[default]
    EagerCancelOnFailure,
    /// Hold units until their `depends` assets are all satisfied, spawning
    /// each wave only after its prerequisites succeed; a prerequisite
    /// failure cancels transitive dependents without ever starting them.
    DependencyOrdered,
}

/// Configuration for a `SupervisedBatch`.
#[derive(Debug, Clone, Copy)]
pub struct SupervisedBatchConfig {
    /// Maximum number of tasks to poll per `SupervisedBatch::poll` invocation.
    /// Prevents a single SupervisedBatch from starving the executor.
    pub poll_budget: usize,
    /// Whether a `WorkError` returned by a registered unit is worth a retry.
    /// Defaults to `WorkError::is_retryable` — permanent `Execution` failures
    /// short-circuit without burning backoff budget. Override when a
    /// SupervisedBatch units wrap genuinely transient failures in
    /// `WorkError::Execution` (e.g. chart targets whose LLM call failed).
    pub is_retryable: fn(&WorkError) -> bool,
    /// Base delay of the jittered-exponential backoff between retry
    /// attempts, forwarded to `common_core::retry::retry_async` as `base_ms`.
    /// Default 100ms — the schedule before this was configurable.
    pub backoff_base: std::time::Duration,
    /// Jitter of the backoff as a percentage (0–100) of the **base** delay
    /// (`base * jitter_pct / 100` added on top of each attempt's sleep),
    /// forwarded to `common_core::retry::retry_async` as `jitter_pct`.
    /// Default `50`.
    pub backoff_jitter_pct: u64,
    /// Spawn discipline. Default [`ExecutionOrder::EagerCancelOnFailure`]
    /// preserves the historical register-then-run behavior.
    pub execution_order: ExecutionOrder,
}

impl PartialEq for SupervisedBatchConfig {
    fn eq(&self, other: &Self) -> bool {
        // The retry predicate is a policy function, not data — fn-pointer
        // addresses are not guaranteed unique, so equality compares the
        // numeric tuning only.
        self.poll_budget == other.poll_budget
            && self.backoff_base == other.backoff_base
            && self.backoff_jitter_pct == other.backoff_jitter_pct
            && self.execution_order == other.execution_order
    }
}

impl Eq for SupervisedBatchConfig {}

impl Default for SupervisedBatchConfig {
    fn default() -> Self {
        Self {
            poll_budget: 64,
            is_retryable: WorkError::is_retryable,
            backoff_base: std::time::Duration::from_millis(100),
            backoff_jitter_pct: 50,
            execution_order: ExecutionOrder::EagerCancelOnFailure,
        }
    }
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum SupervisedBatchError {
    #[error("task already registered: {0}")]
    DuplicateName(ArcIntern<str>),
}

/// Summary of a SupervisedBatch.s execution result.
#[derive(Debug, Default)]
pub struct SupervisedBatchSummary {
    pub completed: Vec<SupervisedBatchEvent>,
    pub panicked: Vec<SupervisedBatchEvent>,
    pub failed: Vec<SupervisedBatchEvent>,
    pub cancelled: Vec<SupervisedBatchEvent>,
}

/// A SupervisedBatch that manages a group of `WvrWorkUnit` tasks with retry, timeout,
/// and dependency-based cancellation. Implements `Future` to drive task completion.
///
/// # Examples
///
/// ```no_run
/// use std::sync::Arc;
/// use fluent_concurrency::batch::SupervisedBatch;
/// use fluent_wvr::{CapabilitySet, WorkContext};
/// use fluent_wvr::wrapper::ComponentAdapter;
///
/// # async fn example() {
/// let rt: Arc<dyn fluent_wvr::WvrRuntime> = Arc::new(fluent_concurrency::runtime::tokio::TokioRuntime);
/// let mut batch = SupervisedBatch::new(rt, CapabilitySet::new());
/// // batch.register(component_a);
/// // batch.register(component_b);
/// let summary = batch.await;
/// assert!(summary.panicked.is_empty() && summary.failed.is_empty());
/// # }
/// ```
/// Type-erased async attempt factory: built fresh per try, so a transient
/// error rebuilds the attempt instead of replaying a consumed future.
type AsyncFactory = Arc<
    dyn Fn() -> Pin<Box<dyn Future<Output = Result<WorkOutput, WorkError>> + Send>> + Send + Sync,
>;

/// A registered unit held back under [`ExecutionOrder::DependencyOrdered`]
/// until its `depends` assets are all satisfied.
enum PendingEntry {
    Sync {
        name: ArcIntern<str>,
        unit: Arc<dyn WvrWorkUnit>,
        ctx: WorkContext,
    },
    Async {
        name: ArcIntern<str>,
        ctx: WorkContext,
        factory: AsyncFactory,
    },
}

impl PendingEntry {
    fn name(&self) -> &ArcIntern<str> {
        match self {
            PendingEntry::Sync { name, .. } | PendingEntry::Async { name, .. } => name,
        }
    }
}

#[must_use = "SupervisedBatch must be awaited to completion to get a SupervisedBatchSummary"]
pub struct SupervisedBatch {
    runtime: Arc<dyn WvrRuntime>,
    caps: CapabilitySet,
    config: SupervisedBatchConfig,
    /// Units held back under `DependencyOrdered` until their dependencies
    /// are satisfied (empty under `EagerCancelOnFailure`, which spawns at
    /// registration).
    pending: Vec<PendingEntry>,
    /// Assets provided by successfully completed units; readiness is scored
    /// against this via `DependencyGraph::ready_nodes`.
    satisfied_assets: HashSet<ArcIntern<str>>,
    /// Transitive dependents of failed units: never started, reported as
    /// `Cancelled(DependencyFailed)` instead.
    doomed: HashSet<ArcIntern<str>>,
    /// Unit name to the assets it provides, recorded at registration so
    /// completions can satisfy dependents without re-querying the graph.
    provides_of: HashMap<ArcIntern<str>, Vec<ArcIntern<str>>>,
    /// Dependency graph: tracks which tasks depend on which assets,
    /// which tasks provide which assets, and an inverted index for
    /// O(1) dependent lookup. Composed from `fluent_dag::dep_graph`.
    graph: DependencyGraph<ArcIntern<str>>,
    task_names: HashMap<tokio::task::Id, ArcIntern<str>>,
    abort_handles: HashMap<ArcIntern<str>, tokio::task::AbortHandle>,
    cancelled_tasks: HashSet<ArcIntern<str>>,
    join_set: JoinSet<Result<WorkOutput, WorkError>>,
    active_count: usize,
    summary: SupervisedBatchSummary,
    done: bool,
}

impl SupervisedBatch {
    /// Creates a new SupervisedBatch with the given runtime and capabilities.
    pub fn new(runtime: Arc<dyn WvrRuntime>, caps: CapabilitySet) -> Self {
        Self::new_with_config(runtime, caps, SupervisedBatchConfig::default())
    }

    /// Creates a new SupervisedBatch with the given runtime, capabilities, and configuration.
    ///
    /// A zero `poll_budget` would starve the executor (the poll loop yields
    /// without progress), so it is clamped to 1 — the smallest budget that
    /// still drains.
    pub fn new_with_config(
        runtime: Arc<dyn WvrRuntime>,
        caps: CapabilitySet,
        mut config: SupervisedBatchConfig,
    ) -> Self {
        config.poll_budget = config.poll_budget.max(1);
        Self {
            runtime,
            caps,
            config,
            pending: Vec::new(),
            satisfied_assets: HashSet::new(),
            doomed: HashSet::new(),
            provides_of: HashMap::new(),
            graph: DependencyGraph::new(),
            task_names: HashMap::new(),
            abort_handles: HashMap::new(),
            cancelled_tasks: HashSet::new(),
            join_set: JoinSet::new(),
            active_count: 0,
            summary: SupervisedBatchSummary::default(),
            done: false,
        }
    }

    /// Registers a `WvrComponent` in the SupervisedBatch. Returns `&mut Self` for builder chaining.
    ///
    /// Returns `Err(BatchError::DuplicateName)` if a unit with the same `name()`
    /// has already been registered. If you intentionally want to replace an
    /// existing task, use `register_or_replace` (not yet implemented — file
    /// a feature request if you need it).
    pub fn register(
        &mut self,
        unit: Arc<dyn WvrComponent>,
    ) -> Result<&mut Self, SupervisedBatchError> {
        let timeout = unit.default_timeout();
        self.register_work_unit_with_context(
            unit,
            WorkContext::for_unit_in_batch(&self.runtime, &self.caps, move |ctx| {
                // The unit's own budget applies when the caller did not pick
                // an explicit context (see `register_with_context`).
                ctx.timeout = timeout;
            }),
        )
    }

    /// Registers a behavior-only `WvrWorkUnit` without the reflection
    /// surface: no `WvrFieldAccess`/`WvrDescribable` impl required.
    ///
    /// Supervision is identical to [`register`](Self::register): same spawn
    /// path, same retry/backoff/timeout accounting, same dependency
    /// cancellation. Prefer this when the unit is pure behavior and never
    /// configured by name or inspected through a schema.
    pub fn register_work_unit(
        &mut self,
        unit: Arc<dyn WvrWorkUnit>,
    ) -> Result<&mut Self, SupervisedBatchError> {
        let timeout = unit.default_timeout();
        let ctx = WorkContext::for_unit_in_batch(&self.runtime, &self.caps, move |ctx| {
            // Same unit-default rule as [`register`](Self::register).
            ctx.timeout = timeout;
        });
        self.register_work_unit_with_context(unit, ctx)
    }

    /// Registers a `WvrComponent` with a custom `WorkContext`.
    ///
    /// Returns `Err(BatchError::DuplicateName)` if a unit with the same `name()`
    /// has already been registered.
    pub fn register_with_context(
        &mut self,
        unit: Arc<dyn WvrComponent>,
        ctx: WorkContext,
    ) -> Result<&mut Self, SupervisedBatchError> {
        self.register_work_unit_with_context(unit, ctx)
    }

    /// Registers a behavior-only `WvrWorkUnit` with a custom `WorkContext`.
    ///
    /// Same accounting as
    /// [`register_with_context`](Self::register_with_context); see
    /// [`register_work_unit`](Self::register_work_unit) for when to prefer
    /// the bare form.
    pub fn register_work_unit_with_context(
        &mut self,
        unit: Arc<dyn WvrWorkUnit>,
        ctx: WorkContext,
    ) -> Result<&mut Self, SupervisedBatchError> {
        let name: ArcIntern<str> = ArcIntern::from(unit.name());
        let depends: Vec<ArcIntern<str>> = unit.depends().to_vec();
        let provides: Vec<ArcIntern<str>> = unit.provides().to_vec();

        self.graph
            .register(&name, &depends, &provides)
            .map_err(|_| SupervisedBatchError::DuplicateName(name.clone()))?;

        self.provides_of.insert(name.clone(), provides);

        if self.config.execution_order == ExecutionOrder::DependencyOrdered {
            self.pending.push(PendingEntry::Sync { name, unit, ctx });
        } else {
            self.spawn_unit(unit, ctx);
        }
        Ok(self)
    }

    /// Registers one async attempt factory under work metadata: the attempt
    /// future is built fresh per try, so a transient error rebuilds the
    /// attempt instead of replaying a consumed future.
    ///
    /// Shares registration, `CURRENT_CAPS`, outcome accounting, retry/backoff,
    /// and deadlines with the sync paths; the explicit `ctx` takes precedence
    /// exactly like [`register_with_context`](Self::register_with_context).
    /// The caller registers ready work — preparation that can fail fast
    /// belongs in the factory's future (surfacing as `Failed`), not before
    /// registration. Unlike sync `execute`, the attempt future may await at
    /// real I/O boundaries, so the whole-unit timeout can fire mid-attempt
    /// and drop it; explicit blocking adapters must hold capacity until the
    /// blocking work actually finishes and must not replay uncertain effects.
    ///
    /// Returns `Err(BatchError::DuplicateName)` for a repeated `name`.
    pub fn register_async<F, Fut>(
        &mut self,
        name: &str,
        depends: &[ArcIntern<str>],
        provides: &[ArcIntern<str>],
        ctx: WorkContext,
        factory: F,
    ) -> Result<&mut Self, SupervisedBatchError>
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<WorkOutput, WorkError>> + Send + 'static,
    {
        let name: ArcIntern<str> = ArcIntern::from(name);
        let depends: Vec<ArcIntern<str>> = depends.to_vec();
        let provides: Vec<ArcIntern<str>> = provides.to_vec();
        let duplicate = name.clone();

        self.graph
            .register(&name, &depends, &provides)
            .map_err(move |_| SupervisedBatchError::DuplicateName(duplicate))?;

        self.provides_of.insert(name.clone(), provides);

        let factory: Arc<F> = Arc::new(factory);
        let erased: AsyncFactory = Arc::new(move || {
            let fut = factory();
            Box::pin(fut) as Pin<Box<dyn Future<Output = Result<WorkOutput, WorkError>> + Send>>
        });
        if self.config.execution_order == ExecutionOrder::DependencyOrdered {
            self.pending.push(PendingEntry::Async {
                name,
                ctx,
                factory: erased,
            });
        } else {
            self.spawn_async_unit(name, ctx, erased);
        }
        Ok(self)
    }

    fn spawn_async_unit(&mut self, name: ArcIntern<str>, ctx: WorkContext, factory: AsyncFactory) {
        let max_retries = ctx.max_retries;
        let timeout = ctx.timeout;
        let is_retryable = self.config.is_retryable;
        let backoff_base = self.config.backoff_base;
        let backoff_jitter_pct = self.config.backoff_jitter_pct;
        let runtime = Arc::clone(&self.runtime);
        // Same task-local capability install as the sync spawn path.
        let caps_for_task = ctx.caps;
        let name_for_future = name.clone();
        let abort = self
            .join_set
            .spawn(
                fluent_wvr::capability::CURRENT_CAPS.scope(caps_for_task, async move {
                    execute_async_with_timeout_and_retry(
                        runtime,
                        factory,
                        name_for_future,
                        max_retries,
                        timeout,
                        is_retryable,
                        backoff_base,
                        backoff_jitter_pct,
                    )
                    .await
                }),
            );

        let id = abort.id();
        self.task_names.insert(id, name.clone());
        self.abort_handles.insert(name, abort);
        self.active_count += 1;
    }

    fn spawn_unit(&mut self, unit: Arc<dyn WvrWorkUnit>, ctx: WorkContext) {
        let name: ArcIntern<str> = ArcIntern::from(unit.name());
        let max_retries = ctx.max_retries;
        let timeout = ctx.timeout;
        let is_retryable = self.config.is_retryable;
        let backoff_base = self.config.backoff_base;
        let backoff_jitter_pct = self.config.backoff_jitter_pct;
        let runtime = Arc::clone(&self.runtime);
        // Q2: install the batch's capability set into the task-local for the
        // lifetime of the task, mirroring `Scope::spawn`. Without this, any
        // `check_capability` call inside `unit.execute` would see an empty
        // `CURRENT_CAPS` and fail with `PermissionDenied` even though the
        // caller supplied caps via `WorkContext`/`SupervisedBatch::new`.
        // `register_with_context` may carry per-unit overrides, so we clone
        // from the effective `ctx` rather than `self.caps`.
        let caps_for_task = ctx.caps.clone();
        let abort = self
            .join_set
            .spawn(
                fluent_wvr::capability::CURRENT_CAPS.scope(caps_for_task, async move {
                    execute_with_timeout_and_retry(
                        runtime,
                        unit,
                        ctx,
                        max_retries,
                        timeout,
                        is_retryable,
                        backoff_base,
                        backoff_jitter_pct,
                    )
                    .await
                }),
            );

        let id = abort.id();
        self.task_names.insert(id, name.clone());
        self.abort_handles.insert(name, abort);
        self.active_count += 1;
    }

    /// Per-task bookkeeping still held: `(task_names, abort_handles)` entry
    /// counts. Test-only: every terminal outcome removes its entries, so a
    /// drained batch must read `(0, 0)`.
    #[cfg(test)]
    pub(crate) fn pending_bookkeeping(&self) -> (usize, usize) {
        (self.task_names.len(), self.abort_handles.len())
    }

    /// Remove a finished task's entries from both bookkeeping maps and
    /// return its name. Removing before dependent cancellation is safe:
    /// aborting a completed task is a no-op, and the dependent lookup
    /// already tolerates a missing handle. An unknown id (JoinSet reuse
    /// across polls) degrades to `"unknown"` rather than panicking the
    /// supervisor; tests assert the drained `(0, 0)` state instead.
    fn take_finished_name(&mut self, id: tokio::task::Id) -> ArcIntern<str> {
        let name = self.task_names.remove(&id).unwrap_or_else(|| {
            debug_assert!(false, "JoinSet id missing from task_names");
            ArcIntern::from("unknown")
        });
        self.abort_handles.remove(&name);
        name
    }

    fn is_ordered(&self) -> bool {
        self.config.execution_order == ExecutionOrder::DependencyOrdered
    }

    /// Record a successful completion: the unit's provided assets satisfy
    /// waiting dependents. No-op under eager ordering.
    fn note_completed(&mut self, name: &ArcIntern<str>) {
        if !self.is_ordered() {
            return;
        }
        if let Some(provides) = self.provides_of.get(name).cloned() {
            self.satisfied_assets.extend(provides);
        }
    }

    /// Record a terminal failure: transitive dependents can never run, so
    /// mark them doomed and report pending ones as cancelled without ever
    /// starting them. Running dependents are still aborted through
    /// `cancel_dependents_of` by the poll arms. No-op under eager ordering.
    fn note_failed(&mut self, name: &ArcIntern<str>) {
        if !self.is_ordered() {
            return;
        }
        for dependent in self.graph.dependents_of(name) {
            self.doomed.insert(dependent);
        }
        self.sweep_doomed();
    }

    /// Drop pending units that can never run, reporting each as
    /// `Cancelled(DependencyFailed)`.
    fn sweep_doomed(&mut self) {
        let mut kept: Vec<PendingEntry> = Vec::with_capacity(self.pending.len());
        for entry in self.pending.drain(..) {
            if self.doomed.contains(entry.name()) {
                let name = match &entry {
                    PendingEntry::Sync { name, .. } | PendingEntry::Async { name, .. } => {
                        name.clone()
                    }
                };
                self.summary
                    .cancelled
                    .push(SupervisedBatchEvent::Cancelled {
                        name,
                        reason: CancelReason::DependencyFailed,
                    });
            } else {
                kept.push(entry);
            }
        }
        self.pending = kept;
    }

    /// Spawn every pending unit whose dependencies are all satisfied.
    /// Doomed units are swept first and never start.
    fn launch_ready(&mut self) {
        if !self.is_ordered() {
            return;
        }
        self.sweep_doomed();
        loop {
            let next = self
                .pending
                .iter()
                .position(|entry| self.graph.is_ready(entry.name(), &self.satisfied_assets));
            let Some(index) = next else {
                break;
            };
            match self.pending.remove(index) {
                PendingEntry::Sync { unit, ctx, .. } => self.spawn_unit(unit, ctx),
                PendingEntry::Async { name, ctx, factory } => {
                    self.spawn_async_unit(name, ctx, factory);
                }
            }
        }
    }

    /// Units that are still pending with nothing running hold dependencies
    /// nobody will ever satisfy (a configuration error): report them as
    /// `Aborted` rather than hanging the batch.
    fn drain_stuck_as_aborted(&mut self) {
        for entry in self.pending.drain(..) {
            let name = match &entry {
                PendingEntry::Sync { name, .. } | PendingEntry::Async { name, .. } => name.clone(),
            };
            self.summary
                .cancelled
                .push(SupervisedBatchEvent::Cancelled {
                    name,
                    reason: CancelReason::Aborted,
                });
        }
    }

    /// Report unsatisfied/cyclic pending units whenever no task is running:
    /// with `active_count == 0` nothing can ever satisfy them, so they are
    /// stuck, not merely waiting. Called before every terminal exit.
    fn drain_if_stuck(&mut self) {
        if self.active_count == 0 && !self.pending.is_empty() {
            self.drain_stuck_as_aborted();
        }
    }

    fn cancel_dependents_of(&mut self, name: &ArcIntern<str>) {
        // Delegate the dependency traversal to `DependencyGraph::dependents_of`,
        // which performs the DFS with cycle detection (ported verbatim from
        // the original hand-rolled implementation). The graph returns the
        // transitive set of nodes that depend on `name`; SupervisedBatch applies the
        // abort side effect to each.
        let to_cancel = self.graph.dependents_of(name);
        for task_name in &to_cancel {
            if let Some(handle) = self.abort_handles.get(task_name)
                && !handle.is_finished()
            {
                handle.abort();
                self.cancelled_tasks.insert(task_name.clone());
            }
        }
    }
}

impl Future for SupervisedBatch {
    type Output = SupervisedBatchSummary;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        if this.done {
            return Poll::Ready(std::mem::take(&mut this.summary));
        }
        // Ordered mode starts the first wave here: registrations only queued,
        // so the initial spawn must happen on first poll (and after every
        // terminal outcome below).
        this.launch_ready();
        this.drain_if_stuck();

        let mut budget = this.config.poll_budget;
        loop {
            let mut join_set = std::pin::Pin::new(&mut this.join_set);
            match join_set.as_mut().poll_join_next_with_id(cx) {
                Poll::Ready(Some(Ok((id, Ok(output))))) => {
                    let name = this.take_finished_name(id);
                    this.note_completed(&name);
                    this.summary
                        .completed
                        .push(SupervisedBatchEvent::Completed { name, output });
                    this.active_count = this.active_count.saturating_sub(1);
                    budget = budget.saturating_sub(1);
                    this.launch_ready();
                }
                Poll::Ready(Some(Ok((id, Err(WorkError::Timeout { .. }))))) => {
                    let name = this.take_finished_name(id);
                    this.cancel_dependents_of(&name);
                    this.note_failed(&name);
                    this.summary
                        .cancelled
                        .push(SupervisedBatchEvent::Cancelled {
                            name,
                            reason: CancelReason::Timeout,
                        });
                    this.active_count = this.active_count.saturating_sub(1);
                    budget = budget.saturating_sub(1);
                    this.launch_ready();
                }
                Poll::Ready(Some(Ok((id, Err(e))))) => {
                    let name = this.take_finished_name(id);
                    this.cancel_dependents_of(&name);
                    this.note_failed(&name);
                    this.summary
                        .failed
                        .push(SupervisedBatchEvent::Failed { name, error: e });
                    this.active_count = this.active_count.saturating_sub(1);
                    budget = budget.saturating_sub(1);
                    this.launch_ready();
                }
                Poll::Ready(Some(Err(e))) => {
                    let name = this.take_finished_name(e.id());
                    if e.is_cancelled() {
                        this.note_failed(&name);
                        let reason = if this.cancelled_tasks.remove(&name) {
                            CancelReason::DependencyFailed
                        } else {
                            CancelReason::Aborted
                        };
                        this.summary
                            .cancelled
                            .push(SupervisedBatchEvent::Cancelled { name, reason });
                    } else if e.is_panic() {
                        this.cancel_dependents_of(&name);
                        this.note_failed(&name);
                        this.summary.panicked.push(SupervisedBatchEvent::Panicked {
                            name,
                            info: panic_payload_message(e.into_panic()),
                        });
                    } else {
                        this.cancel_dependents_of(&name);
                        this.note_failed(&name);
                        this.summary.panicked.push(SupervisedBatchEvent::Panicked {
                            name,
                            info: "task terminated abnormally".into(),
                        });
                    }
                    this.active_count = this.active_count.saturating_sub(1);
                    budget = budget.saturating_sub(1);
                    this.launch_ready();
                }
                Poll::Ready(None) => {
                    this.drain_if_stuck();
                    this.done = true;
                    return Poll::Ready(std::mem::take(&mut this.summary));
                }
                Poll::Pending => {
                    if this.active_count == 0 {
                        this.drain_if_stuck();
                        this.done = true;
                        return Poll::Ready(std::mem::take(&mut this.summary));
                    }
                    return Poll::Pending;
                }
            }

            if budget == 0 {
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }

            if this.active_count == 0 {
                this.drain_if_stuck();
                this.done = true;
                return Poll::Ready(std::mem::take(&mut this.summary));
            }
        }
    }
}

impl Drop for SupervisedBatch {
    fn drop(&mut self) {
        if !self.done {
            self.join_set.abort_all();
        }
    }
}

/// Shared retry/timeout driver behind both attempt shapes: the timeout
/// bounds the await/retry loop around the per-attempt future — it does
/// **not** preempt a synchronous body (see below). One generic core so the
/// backoff math, the abort-yield discipline, and the deadline race live in
/// exactly one place; the sync/async wrappers differ only in how they build
/// one attempt and how they name it on timeout.
async fn run_attempt_with_timeout_and_retry<F, Fut>(
    runtime: Arc<dyn WvrRuntime>,
    unit_name: &str,
    max_retries: u32,
    timeout: Duration,
    is_retryable: fn(&WorkError) -> bool,
    backoff_base: Duration,
    backoff_jitter_pct: u64,
    attempt: F,
) -> Result<WorkOutput, WorkError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<WorkOutput, WorkError>>,
{
    // Yield to allow pending abort signals to be processed before
    // executing the first attempt.
    tokio::task::yield_now().await;
    // `retry_async` schedules in whole milliseconds; sub-ms bases round up
    // so a zero base still sleeps instead of spinning.
    let backoff_base_ms = u64::try_from(backoff_base.as_millis().max(1).min(u128::from(u64::MAX)))
        .unwrap_or(u64::MAX);
    let fut = async {
        common_core::retry::retry_async_with_sleep(
            max_retries.saturating_add(1).max(1),
            backoff_base_ms,
            backoff_jitter_pct as u32,
            is_retryable,
            |d| runtime.sleep(d),
            attempt,
        )
        .await
    };

    if timeout.is_zero() {
        fut.await
    } else {
        let deadline = runtime.sleep(timeout);
        tokio::pin!(deadline);
        tokio::select! {
            result = fut => result,
            () = &mut deadline => Err(WorkError::Timeout {
                duration: timeout,
                unit: unit_name.to_string(),
            }),
        }
    }
}

/// Run one unit with a whole-unit timeout budget and retry-with-backoff.
/// Drives attempts through the shared retry/timeout core; see that core
/// for the attempt-shape contract.
///
/// # Timeout guarantee (hard)
///
/// The timeout bounds the await/retry loop around the synchronous
/// `execute` body — it does **not** preempt that body. A body that blocks
/// past its budget (sleep, busy-loop, blocking I/O) holds its worker: the
/// deadline cannot fire until `execute` returns, and then the finished
/// inner wins the race, so the summary reports `completed`, late — never
/// a prompt `cancelled`. A retry scheduled after such an overrun may
/// overlap the still-running zombie, so attempts of a non-idempotent unit
/// can run concurrently while the summary already moved on.
///
/// `cancelled` with `CancelReason::Timeout` is reachable only where the
/// task suspends at an await point — between-attempt backoff — so the
/// deadline can fire. This is why `WvrWorkUnit::execute` must be
/// non-blocking (see its purity contract): a blocking body defeats the
/// supervisor's timeout and retry invariants by construction.
///
/// A cooperative cancellation token threaded through the context is the
/// deferred alternative (it would let bodies observe the budget). It is
/// not implemented here: it changes the `WvrWorkUnit` signature for every
/// implementor, it still cannot preempt a truly blocked syscall, and the
/// guarantee above is exactly accounted without it.
async fn execute_with_timeout_and_retry(
    runtime: Arc<dyn WvrRuntime>,
    unit: Arc<dyn WvrWorkUnit>,
    ctx: WorkContext,
    max_retries: u32,
    timeout: Duration,
    is_retryable: fn(&WorkError) -> bool,
    backoff_base: Duration,
    backoff_jitter_pct: u64,
) -> Result<WorkOutput, WorkError> {
    let name = unit.name().to_string();
    run_attempt_with_timeout_and_retry(
        runtime,
        &name,
        max_retries,
        timeout,
        is_retryable,
        backoff_base,
        backoff_jitter_pct,
        || async {
            // Allow abort signals to be processed before each attempt.
            tokio::task::yield_now().await;
            // Blocking bodies park via `block_in_place` on multi-thread
            // so the scheduler replaces the worker and N shards run in
            // parallel; the timeout still cannot preempt the body (H5
            // pin holds). Panics propagate to the JoinSet as before.
            // Intentionally NOT wrapped in catch_unwind so that panics
            // propagate through JoinSet as JoinError::Panic. This ensures
            // SupervisedBatch::poll intercepts them and triggers the dependency-aware
            // cancellation graph via cancel_dependents_of.
            if tokio::runtime::Handle::try_current()
                .is_ok_and(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
            {
                tokio::task::block_in_place(|| unit.execute(&ctx))
            } else {
                unit.execute(&ctx)
            }
        },
    )
    .await
}

/// Async twin of [`execute_with_timeout_and_retry`]: the attempt future is
/// built fresh per try by `factory`, so a transient error rebuilds the
/// attempt instead of replaying a consumed future.
///
/// Unlike the sync body — which never yields, so the timeout can only fire
/// between attempts — an async attempt yields at real I/O boundaries, so the
/// whole-unit timeout can fire mid-attempt and drop the in-flight future.
/// Panics propagate to the `JoinSet` exactly like the sync path (recorded
/// as `Panicked`, dependents cancelled, never restarted).
async fn execute_async_with_timeout_and_retry(
    runtime: Arc<dyn WvrRuntime>,
    factory: AsyncFactory,
    name: ArcIntern<str>,
    max_retries: u32,
    timeout: Duration,
    is_retryable: fn(&WorkError) -> bool,
    backoff_base: Duration,
    backoff_jitter_pct: u64,
) -> Result<WorkOutput, WorkError> {
    run_attempt_with_timeout_and_retry(
        runtime,
        &name,
        max_retries,
        timeout,
        is_retryable,
        backoff_base,
        backoff_jitter_pct,
        || async {
            // Allow abort signals to be processed before each attempt.
            tokio::task::yield_now().await;
            factory().await
        },
    )
    .await
}

#[cfg(test)]
#[path = "../tests/timeout_contract.rs"]
mod timeout_contract_tests;

#[cfg(test)]
#[path = "../tests/batch_ordered_stuck.rs"]
mod batch_ordered_stuck_tests;
