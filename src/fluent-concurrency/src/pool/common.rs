//! Shared worker-loop internals for every public pool shape.
//!
//! Private to the `pool` module tree (`pub(crate)` seams): `spawn_workers`
//! is the one worker loop every pool parameterizes, `run_wrapped` is the
//! abort-racing reply path shared by both result pools, and
//! `spawn_queue_workers` / `spawn_priority_workers` are the two queue
//! disciplines. No pool shape keeps a private copy.

use std::future::Future;
use std::sync::Arc;

use fluent_wvr::WvrRuntime;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use super::queue::Queue;

/// Internal wrapper pairing a job with a oneshot sender for its result and an
/// optional abort signal. When the signal fires while the handler is running,
/// the handler future is dropped and the sender is dropped without a result —
/// the submitter observes [`ResultPoolError::Canceled`]. Shared by
/// `ResultPool` and `PriorityResultPool`.
pub(crate) struct WrappedJob<T, R, E> {
    pub(crate) job: T,
    pub(crate) result_tx: tokio::sync::oneshot::Sender<Result<R, E>>,
    pub(crate) abort: Option<crate::stream::StreamAbort>,
}

/// Runs `on_exit` when dropped: worker teardown always runs.
pub(crate) struct OnExit<E: Fn()>(Arc<E>);

impl<E: Fn()> Drop for OnExit<E> {
    fn drop(&mut self) {
        (self.0.as_ref())();
    }
}

/// Run factory-built work under a shared unwind boundary.
///
/// Defers both closure invocation and polling inside one guarded
/// future, reporting once and retiring the worker on failure.
pub(crate) async fn run_panic_guarded<F, Fut>(pool: &'static str, build_and_run: F) -> bool
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = ()> + Send,
{
    let guarded = async move { build_and_run().await };
    match futures_util::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(guarded)).await {
        Ok(()) => true,
        Err(payload) => {
            report_worker_panic(pool, &*payload);
            false
        }
    }
}

/// Wait for a result reply, racing an optional abort signal.
///
/// A fired signal resolves promptly without waiting for queued work.
pub(crate) async fn await_result_with_abort<R, E>(
    rx: tokio::sync::oneshot::Receiver<Result<R, E>>,
    abort: Option<crate::stream::StreamAbort>,
) -> Result<R, super::result::ResultPoolError<E>> {
    match abort {
        None => rx
            .await
            .map_err(|_| super::result::ResultPoolError::Canceled)?
            .map_err(super::result::ResultPoolError::Inner),
        Some(signal) => {
            if signal.is_cancelled() {
                return Err(super::result::ResultPoolError::Canceled);
            }
            let cancelled = signal.cancelled();
            tokio::pin!(cancelled);
            tokio::select! {
                biased;
                () = &mut cancelled => Err(super::result::ResultPoolError::Canceled),
                res = rx => res
                    .map_err(|_| super::result::ResultPoolError::Canceled)?
                    .map_err(super::result::ResultPoolError::Inner),
            }
        }
    }
}

/// Spawn `cap` worker tasks running one shared worker core.
///
/// Each worker loops: `next_job().await` resolves to `Some(job)` when work is
/// available or `None` when the pool is shutting down, and `handle(job).await`
/// processes it. `next_job` encapsulates the pool's queue discipline — the
/// `Queue`-backed pools `select!` between a shutdown notification and `pop`
/// (so shutdown can preempt a pending pop); the priority pool drains its queue
/// and then waits on shutdown/notify (drain-then-wait). `handle` runs the job;
/// result pools also reply through the job's oneshot channel. This is the one
/// worker loop every public pool type parameterizes.
///
/// `handle` returns `false` to retire the worker: a caught handler failure
/// (never a replayed panic) ends that worker instead of silently continuing
/// on possibly-damaged shared state. `on_exit` runs once per worker exit.
/// The pool uses it to track live workers, close admission, and discard
/// leftovers when the last one is gone.
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn spawn_workers<J, F, Fut, H, HFut, E>(
    runtime: Arc<dyn WvrRuntime>,
    cap: usize,
    next_job: F,
    handle: H,
    on_exit: E,
) -> Vec<JoinHandle<()>>
where
    J: Send + 'static,
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Option<J>> + Send + 'static,
    H: Fn(J) -> HFut + Send + Sync + 'static,
    HFut: Future<Output = bool> + Send + 'static,
    E: Fn() + Send + Sync + 'static,
{
    let next_job = Arc::new(next_job);
    let handle = Arc::new(handle);
    let on_exit = Arc::new(on_exit);
    let mut workers = Vec::with_capacity(cap);
    for _ in 0..cap {
        let n = Arc::clone(&next_job);
        let h = Arc::clone(&handle);
        let e = Arc::clone(&on_exit);
        let r = Arc::clone(&runtime);
        workers.push(r.spawn(Box::pin(async move {
            let _guard = OnExit(e);
            while let Some(job) = n().await {
                if !h(job).await {
                    break;
                }
            }
        })));
    }
    workers
}

/// Run a wrapped job's handler, racing it against the optional abort signal.
///
/// When the abort fires mid-flight, the handler future is dropped (cancelling
/// its transport — an in-flight HTTP call is aborted, a worker slot is freed)
/// and the oneshot sender is dropped without a result, so the submitter
/// observes [`ResultPoolError::Canceled`]. Without an abort signal this is
/// exactly `result_tx.send(handler(job).await)`. Shared by `ResultPool` and
/// `PriorityResultPool`.
pub(crate) async fn run_wrapped<T, R, E, F, Fut>(wrapped: WrappedJob<T, R, E>, handler: Arc<F>)
where
    T: Send + 'static,
    R: Send + 'static,
    E: Send + 'static,
    F: Fn(T) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<R, E>> + Send,
{
    let WrappedJob {
        job,
        result_tx,
        abort,
    } = wrapped;
    // Abort before construction: a fired signal never builds the handler
    // future — canceled admission neither sends nor constructs.
    if abort
        .as_ref()
        .is_some_and(crate::stream::StreamAbort::is_cancelled)
    {
        return;
    }
    let fut = handler(job);
    match abort {
        Some(abort) => {
            let cancelled = abort.cancelled();
            tokio::pin!(fut);
            tokio::pin!(cancelled);
            tokio::select! {
                r = &mut fut => { let _ = result_tx.send(r); }
                () = &mut cancelled => {}
            }
        }
        None => {
            let _ = result_tx.send(fut.await);
        }
    }
}

/// Report a caught handler failure at the worker boundary: log the payload
/// (failures must never vanish silently) so the retiring worker is
/// observable. The panicked job is consumed by the unwind — never replayed.
pub(crate) fn report_worker_panic(pool: &str, payload: &(dyn std::any::Any + Send)) {
    let detail = payload
        .downcast_ref::<&str>()
        .map(ToString::to_string)
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| String::from("<non-string panic payload>"));
    tracing::error!(pool = %pool, payload = %detail, "pool worker retired after handler panic");
}

/// Spawn `cap` workers for a `Queue`-backed pool. Each worker
/// `select!`s between a shutdown notification and `pop`, so shutdown can
/// preempt a pending pop; `handle` runs each job. Shared by `WorkerPool`
/// and `ResultPool`.
pub(crate) fn spawn_queue_workers<J, H, HFut, E>(
    runtime: Arc<dyn WvrRuntime>,
    cap: usize,
    queue: &Arc<Queue<J>>,
    shutdown: &Arc<Notify>,
    handle: H,
    on_exit: E,
) -> Vec<JoinHandle<()>>
where
    J: Send + 'static,
    H: Fn(J) -> HFut + Send + Sync + 'static,
    HFut: Future<Output = bool> + Send + 'static,
    E: Fn() + Send + Sync + 'static,
{
    spawn_workers(
        runtime,
        cap,
        {
            let queue = Arc::clone(queue);
            let shutdown = Arc::clone(shutdown);
            move || {
                let queue = Arc::clone(&queue);
                let shutdown = Arc::clone(&shutdown);
                async move {
                    tokio::select! {
                        () = shutdown.notified() => None,
                        item = queue.pop() => item,
                    }
                }
            }
        },
        handle,
        on_exit,
    )
}

/// Spawn `cap` workers for `PriorityResultPool`. Each worker pops one
/// job from the shared `PriorityQueue` (priority desc, FIFO within
/// priority) and, when empty, waits for a submit notification or shutdown.
///
/// Shutdown is signaled through a `watch` channel rather than a `Notify`
/// because `Notify::notify_waiters` does **not** store a permit: a worker that
/// re-registers its shutdown future *after* `notify_waiters` would miss the
/// wake and park forever. `watch::Receiver::changed()` is sticky — a receiver
/// that registers after the send sees it immediately. (The same reasoning
/// means `PriorityQueue::close` cannot be the only shutdown path for a
/// worker mid-`pop` — the outer sticky watch closes that race.)
pub(crate) fn spawn_priority_workers<T, R, E, H, HFut, X>(
    runtime: Arc<dyn WvrRuntime>,
    cap: usize,
    queue: &Arc<crate::queue::PriorityQueue<WrappedJob<T, R, E>>>,
    shutdown: &tokio::sync::watch::Receiver<bool>,
    handle: H,
    on_exit: X,
) -> Vec<JoinHandle<()>>
where
    T: Send + 'static,
    R: Send + 'static,
    E: Send + 'static,
    H: Fn(WrappedJob<T, R, E>) -> HFut + Send + Sync + 'static,
    HFut: Future<Output = bool> + Send + 'static,
    X: Fn() + Send + Sync + 'static,
{
    spawn_workers(
        runtime,
        cap,
        {
            let queue = Arc::clone(queue);
            let shutdown = shutdown.clone();
            move || {
                let queue = Arc::clone(&queue);
                let mut shutdown = shutdown.clone();
                async move {
                    let shutdown = shutdown.changed();
                    tokio::pin!(shutdown);
                    // `biased` so a shutdown that is already pending (a leftover
                    // job-wake permit, or a close that landed while this worker was
                    // mid-loop) is never shadowed by the job notify. `queue.pop()`
                    // internally registers its notify before checking the queue
                    // (the anti-missed-wakeup discipline from `Queue::pop`) and
                    // parks until an item arrives or the queue is closed.
                    tokio::select! {
                        biased;
                        _ = &mut shutdown => None,
                        item = queue.pop() => item,
                    }
                }
            }
        },
        handle,
        on_exit,
    )
}
