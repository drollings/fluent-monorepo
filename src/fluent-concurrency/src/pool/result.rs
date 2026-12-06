//! Result-returning worker pool (`ResultPool`), re-exported through the
//! `pool` facade.

use std::future::Future;
use std::sync::Arc;

use common_core::capacity::nonzero_capacity;
use fluent_wvr::WvrRuntime;
use thiserror::Error;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use super::common::{run_wrapped, spawn_queue_workers, WrappedJob};
use super::queue::Queue;
use super::traits::{PoolError, RequestPool};

/// Error type for `ResultPool::submit`.
#[derive(Error, Debug)]
pub enum ResultPoolError<E> {
    /// The pool's queue is full or closed.
    #[error("pool error: {0}")]
    Pool(#[from] PoolError),
    /// The handler returned an error.
    #[error("handler error: {0}")]
    Inner(E),
    /// The response channel was canceled (worker panicked or pool shut down).
    #[error("response canceled")]
    Canceled,
}

/// Map a `ResultPoolError` into a domain error with per-arm closures.
///
/// Single generic home for the pool→domain mapping every queue composes.
pub fn map_pool_error<E, F>(
    error: ResultPoolError<E>,
    on_pool: impl FnOnce(PoolError) -> F,
    on_canceled: impl FnOnce() -> F,
    on_inner: impl FnOnce(E) -> F,
) -> F {
    match error {
        ResultPoolError::Pool(pool) => on_pool(pool),
        ResultPoolError::Canceled => on_canceled(),
        ResultPoolError::Inner(inner) => on_inner(inner),
    }
}

/// Worker pool where the handler returns a `Result<R, E>` and `submit`
/// returns a future resolving to that result.
///
/// `submit` waits for queue space; `try_submit` fails fast with
/// `Pool(Full)` instead. Same rule as every other pool here.
pub struct ResultPool<T, R, E>
where
    T: Send + 'static,
    R: Send + 'static,
    E: Send + 'static,
{
    queue: Arc<Queue<WrappedJob<T, R, E>>>,
    workers: Vec<JoinHandle<()>>,
    worker_count: usize,
    shutdown: Arc<Notify>,
}

impl<T, R, E> ResultPool<T, R, E>
where
    T: Send + Sync + 'static,
    R: Send + 'static,
    E: Send + 'static,
{
    /// Creates a new result pool with `cap` workers and a queue of `queue_capacity`.
    /// The handler receives a job and returns `Result<R, E>`.
    ///
    /// Panics on zero `cap` or zero `queue_capacity`: no workers would
    /// drain submits, and no slots would hold them, hanging submitters.
    #[allow(clippy::needless_pass_by_value)]
    pub fn new<F, Fut>(
        runtime: Arc<dyn WvrRuntime>,
        cap: usize,
        queue_capacity: usize,
        handler: F,
    ) -> Self
    where
        F: Fn(T) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<R, E>> + Send,
    {
        let cap = nonzero_capacity(cap, "result pool worker")
            .unwrap_or_else(|refused| panic!("{refused}"))
            .get();
        let queue: Arc<Queue<WrappedJob<T, R, E>>> =
            Arc::new(Queue::new(queue_capacity).unwrap_or_else(|refused| panic!("{refused}")));
        let shutdown = Arc::new(Notify::new());
        let handler = Arc::new(handler);
        let workers = spawn_queue_workers(runtime, cap, &queue, &shutdown, {
            let handler = Arc::clone(&handler);
            move |wrapped: WrappedJob<T, R, E>| {
                let handler = Arc::clone(&handler);
                async move {
                    run_wrapped(wrapped, handler).await;
                }
            }
        });

        Self {
            queue,
            workers,
            worker_count: cap,
            shutdown,
        }
    }

    /// Returns the configured number of workers.
    pub fn worker_count(&self) -> usize {
        self.worker_count
    }

    /// Submits a job and awaits the handler's result, waiting for queue
    /// space when full. Returns `ResultPoolError::Canceled` if the worker
    /// panics, the pool shuts down, or the submission's abort signal fires.
    /// Fail-fast instead with [`try_submit`](Self::try_submit).
    pub async fn submit(&self, job: T) -> Result<R, ResultPoolError<E>> {
        self.submit_inner(job, true, None).await
    }

    /// Fail-fast submit: a full queue yields `Pool(Full)` immediately
    /// instead of waiting. Same handler path as [`submit`](Self::submit).
    pub async fn try_submit(&self, job: T) -> Result<R, ResultPoolError<E>> {
        self.submit_inner(job, false, None).await
    }

    /// Fail-fast batch: like [`submit_all`](Self::submit_all) but a full
    /// queue fails that job with `Pool(Full)` instead of waiting.
    pub async fn try_submit_all(
        &self,
        jobs: Vec<T>,
        abort: Option<crate::stream::StreamAbort>,
    ) -> Vec<Result<R, ResultPoolError<E>>> {
        let futures: Vec<_> = jobs
            .into_iter()
            .map(|job| self.submit_inner(job, false, abort.clone()))
            .collect();
        futures_util::future::join_all(futures).await
    }

    /// Waiting submit under its explicit backpressure name: identical to
    /// [`submit`](Self::submit). Kept so existing call sites keep resolving.
    pub async fn submit_with_backpressure(&self, job: T) -> Result<R, ResultPoolError<E>> {
        self.submit(job).await
    }

    /// Submits a job with an optional abort signal and awaits the result,
    /// waiting for queue space when full. When the abort fires mid-flight
    /// the handler future is dropped and the submitter observes
    /// [`ResultPoolError::Canceled`]. Fail-fast instead with
    /// [`try_submit_with_abort`](Self::try_submit_with_abort).
    pub async fn submit_with_abort(
        &self,
        job: T,
        abort: Option<crate::stream::StreamAbort>,
    ) -> Result<R, ResultPoolError<E>> {
        self.submit_inner(job, true, abort).await
    }

    /// Fail-fast submit with an abort signal: a full queue yields
    /// `Pool(Full)` immediately; otherwise races like `submit_with_abort`.
    pub async fn try_submit_with_abort(
        &self,
        job: T,
        abort: Option<crate::stream::StreamAbort>,
    ) -> Result<R, ResultPoolError<E>> {
        self.submit_inner(job, false, abort).await
    }

    /// Single submit core for this pool: oneshot plus push plus receive live
    /// here exactly once. `backpressure` selects fail-fast `push` vs waiting
    /// `push_wait`; `abort` races the handler via `run_wrapped`. Error
    /// variants (`Full` vs `Closed` vs `Canceled`) are unchanged.
    async fn submit_inner(
        &self,
        job: T,
        backpressure: bool,
        abort: Option<crate::stream::StreamAbort>,
    ) -> Result<R, ResultPoolError<E>> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let wrapped = WrappedJob {
            job,
            result_tx: tx,
            abort,
        };
        if backpressure {
            self.queue.push_wait(wrapped).await?;
        } else {
            self.queue.push(wrapped)?;
        }
        rx.await
            .map_err(|_| ResultPoolError::Canceled)?
            .map_err(ResultPoolError::Inner)
    }

    /// Submits every job concurrently and returns per-job outcomes in
    /// submission order, waiting for queue space per job. No spawning and
    /// no new pool. Fail-fast instead with [`try_submit_all`](Self::try_submit_all).
    pub async fn submit_all(
        &self,
        jobs: Vec<T>,
        abort: Option<crate::stream::StreamAbort>,
    ) -> Vec<Result<R, ResultPoolError<E>>> {
        let futures: Vec<_> = jobs
            .into_iter()
            .map(|job| self.submit_inner(job, true, abort.clone()))
            .collect();
        futures_util::future::join_all(futures).await
    }

    /// Shuts down the pool: closes the queue, notifies workers, and awaits their completion.
    pub async fn shutdown(self) {
        self.queue.close();
        self.shutdown.notify_waiters();
        for w in self.workers {
            let _ = w.await;
        }
    }
}

impl<T, R, E> RequestPool for ResultPool<T, R, E>
where
    T: Send + Sync + 'static,
    R: Send + 'static,
    E: Send + 'static,
{
    type Job = T;
    type Output = R;
    type Error = E;
    async fn submit(&self, job: Self::Job) -> Result<Self::Output, ResultPoolError<Self::Error>> {
        ResultPool::submit(self, job).await
    }
    async fn submit_with_abort(
        &self,
        job: Self::Job,
        abort: Option<crate::stream::StreamAbort>,
    ) -> Result<Self::Output, ResultPoolError<Self::Error>> {
        ResultPool::submit_with_abort(self, job, abort).await
    }
    fn worker_count(&self) -> usize {
        ResultPool::worker_count(self)
    }
    async fn shutdown(self) {
        ResultPool::shutdown(self).await;
    }
}
