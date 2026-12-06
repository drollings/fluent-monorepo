//! Fire-and-forget worker pool (`WorkerPool`), re-exported through the
//! `pool` facade.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use common_core::capacity::nonzero_capacity;
use fluent_wvr::WvrRuntime;
use tokio::task::JoinHandle;

use super::PoolShutdownMode;
use super::common::spawn_queue_workers;
use super::queue::Queue;
use super::traits::{PoolError, SinkPool};

/// A bounded worker pool that spawns `cap` tokio tasks to process jobs from a shared queue.
///
/// # Examples
///
/// ```no_run
/// use std::sync::Arc;
/// use fluent_concurrency::pool::WorkerPool;
/// use fluent_wvr::WvrRuntime;
///
/// # async fn example() {
/// let rt: Arc<dyn WvrRuntime> = Arc::new(fluent_concurrency::runtime::tokio::TokioRuntime);
/// let pool = WorkerPool::new(rt, 4, 100, |n: i32| async move {
///     println!("processing {n}");
/// });
///
/// pool.try_submit(1).await.unwrap();
/// pool.try_submit(2).await.unwrap();
/// pool.shutdown().await;
/// # }
/// ```
pub struct WorkerPool<T: Send + 'static> {
    queue: Arc<Queue<T>>,
    workers: Vec<JoinHandle<()>>,
}

impl<T: Send + Sync + 'static> WorkerPool<T> {
    /// Creates a new worker pool with `cap` workers and a queue of `queue_capacity`.
    /// All worker tasks are spawned through the injected `runtime` to avoid ambient
    /// `tokio::spawn` calls in the Data Plane.
    ///
    /// Panics on zero `cap` or zero `queue_capacity`: no workers would
    /// drain submits, and no slots would hold them, hanging submitters.
    /// Prefer [`try_new`](Self::try_new) when either bound comes from
    /// configuration or arithmetic rather than a literal.
    #[allow(clippy::needless_pass_by_value)]
    pub fn new<F, Fut>(
        runtime: Arc<dyn WvrRuntime>,
        cap: usize,
        queue_capacity: usize,
        handler: F,
    ) -> Self
    where
        F: Fn(T) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send,
    {
        Self::try_new(runtime, cap, queue_capacity, handler)
            .unwrap_or_else(|refused| panic!("{refused}"))
    }

    /// Fallible form of [`new`](Self::new): zero `cap` or zero
    /// `queue_capacity` is a typed [`CapacityError`](super::traits::CapacityError),
    /// never a hung submitter.
    #[allow(clippy::needless_pass_by_value)]
    pub fn try_new<F, Fut>(
        runtime: Arc<dyn WvrRuntime>,
        cap: usize,
        queue_capacity: usize,
        handler: F,
    ) -> Result<Self, super::traits::CapacityError>
    where
        F: Fn(T) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send,
    {
        let cap = nonzero_capacity(cap, "worker pool worker")
            .map_err(|_| super::traits::CapacityError {
                what: "worker pool worker",
                got: cap,
            })?
            .get();
        let queue = Arc::new(Queue::new(queue_capacity)?);
        let handler = Arc::new(handler);
        let live = Arc::new(AtomicUsize::new(cap));
        let workers = spawn_queue_workers(
            runtime,
            cap,
            &queue,
            move |job: T| {
                let handler = Arc::clone(&handler);
                async move { super::common::run_panic_guarded("WorkerPool", || handler(job)).await }
            },
            {
                let queue = Arc::clone(&queue);
                let live = Arc::clone(&live);
                move || {
                    if live.fetch_sub(1, Ordering::AcqRel) == 1 {
                        let _ = queue.close_and_drain();
                    }
                }
            },
        );

        Ok(Self { queue, workers })
    }

    /// Tries to submit a job without waiting. Returns `Err(Full)` if the queue is at capacity.
    // `unknown_lints` first: `unused_async_trait_impl` exists only on newer
    // clippy (older toolchains reject the unknown name under `-D warnings`,
    // newer ones may fire it) — the allow must be version-proof.
    #[allow(unknown_lints, clippy::unused_async, clippy::unused_async_trait_impl)]
    pub async fn try_submit(&self, job: T) -> Result<(), PoolError> {
        self.queue.push(job)
    }

    /// Submits a job, waiting if the queue is full.
    /// Returns `Err(Closed)` if the queue is closed.
    pub async fn submit(&self, job: T) -> Result<(), PoolError> {
        self.queue.push_wait(job).await
    }

    /// Shuts the pool down: closes the queue, notifies workers, and awaits their completion.
    /// Leftovers no worker remained to pick up (retired workers) are ejected.
    pub async fn shutdown(self) {
        self.shutdown_with(PoolShutdownMode::Drain).await;
    }

    /// Explicit shutdown contract: `Drain` closes the queue and runs
    /// buffered items out; `DiscardQueued` ejects buffered items up front
    /// and exits without running them.
    pub async fn shutdown_with(mut self, mode: PoolShutdownMode) {
        match mode {
            PoolShutdownMode::Drain => self.queue.close(),
            PoolShutdownMode::DiscardQueued => {
                let _ = self.queue.close_and_drain();
            }
        }
        for w in std::mem::take(&mut self.workers) {
            let _ = w.await;
        }
        let _ = self.queue.close_and_drain();
    }
}

impl<T: Send + 'static> Drop for WorkerPool<T> {
    fn drop(&mut self) {
        self.queue.close();
        for w in &self.workers {
            w.abort();
        }
        let _ = self.queue.close_and_drain();
    }
}

impl<T: Send + Sync + 'static> SinkPool for WorkerPool<T> {
    type Job = T;
    async fn submit(&self, job: Self::Job) -> Result<(), PoolError> {
        WorkerPool::submit(self, job).await
    }
    fn worker_count(&self) -> usize {
        self.workers.len()
    }
    async fn shutdown(self) {
        WorkerPool::shutdown(self).await;
    }
}
