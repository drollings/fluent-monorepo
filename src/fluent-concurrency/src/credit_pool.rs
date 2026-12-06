//! Credit-gated bounded worker pool: a [`WorkerPool`] whose submissions are
//! additionally bounded by a [`CreditFlow`] pair (chain backpressure).
//!
//! The shape was extracted from the router's two structurally-identical
//! workers — the parse-review worker and the entity-link overlay worker
//! (`server/review.rs`, `server/entity_link.rs`). Each worker is a
//! `WorkerPool` whose `submit` path acquires a credit token before enqueuing
//! and whose handler releases the token via [`crate::flow::CreditReceiver::recv`] after
//! each processed job. Centralizing it removes the drift risk that a third
//! copy-pasted worker gets the `CreditSpec` formulas or the worker cap wrong.
//!
//! **Load-bearing tuning.** The defaults in [`CreditGatedConfig`] (worker
//! cap `2`, `initial = credit_limit.max(1)`, `more_after =
//! (credit_limit / 2).max(1)`) match both originating workers byte-for-byte —
//! do not "improve" them without changing every consumer's behavior.
//!
//! [`CreditFlow`]: crate::flow

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use fluent_wvr::WvrRuntime;
use std::sync::Mutex;
use tokio::sync::Notify;

use common_core::sync::lock;

use crate::flow::{self, CreditSender, CreditSpec};
use crate::pool::{PoolError, SinkPool, WorkerPool};

/// Tuning for [`CreditGatedPool`]: the worker cap and the credit-formula
/// parameters, previously hard-coded magic (`WORKER_CAP = 2`,
/// `initial = limit.max(1)`, `more_after = (limit / 2).max(1)`).
/// Defaults reproduce those values byte-for-byte.
#[derive(Debug, Clone, Copy)]
pub struct CreditGatedConfig {
    /// Worker task count.
    pub worker_cap: usize,
    /// Floor for the initial credit (`credit_limit.max(..)`).
    pub min_initial_credit: usize,
    /// Divisor for the refill batch (`credit_limit / ..`).
    pub refill_divisor: usize,
    /// Floor for the refill batch (`(..).max(..)`).
    pub min_refill_batch: usize,
}

impl Default for CreditGatedConfig {
    fn default() -> Self {
        Self {
            worker_cap: 2,
            min_initial_credit: 1,
            refill_divisor: 2,
            min_refill_batch: 1,
        }
    }
}

/// A bounded worker pool whose submissions are gated by a credit flow.
///
/// [`submit`](Self::submit) acquires a credit token before enqueuing (blocking
/// only when credit is exhausted — the hot path returns immediately
/// otherwise) and the handler releases the token once per processed job. A
/// drained pool returns [`PoolError::Closed`]; the inner queue's full state is
/// handled by backpressure (`submit` waits for space — `PoolError::Full` is
/// the synchronous fast-path error and is never returned on the submit path).
pub struct CreditGatedPool<J: Send + 'static> {
    pool: Mutex<Option<Arc<WorkerPool<J>>>>,
    /// Set under the pool mutex in `drain`, checked under the same mutex
    /// in `submit` and re-checked after the credit gate: submit-before-drain
    /// runs, drain-before-submit is `Closed`, and a concurrent pair resolves
    /// to either (both sound — the in-flight counter below keeps the pool
    /// alive for the winner).
    closed: AtomicBool,
    /// Snapshots currently outside the mutex (submitted but not yet
    /// returned). `drain` waits for zero before shutting down, so the
    /// shutdown always observes the last `Arc`.
    inflight: AtomicUsize,
    /// Woken when `inflight` reaches zero.
    drain_wake: Notify,
    credit: CreditSender,
    worker_count: usize,
}

/// Balances the [`CreditGatedPool::inflight`] count on every exit path,
/// including task cancellation (which drops the submit future).
struct InFlight<'a, J: Send + 'static> {
    pool: &'a CreditGatedPool<J>,
}

impl<J: Send + 'static> Drop for InFlight<'_, J> {
    fn drop(&mut self) {
        if self.pool.inflight.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.pool.drain_wake.notify_waiters();
        }
    }
}

/// Releases its credit token on drop, including panic and cancel paths.
struct CreditReturn(Arc<flow::CreditReceiver>);

impl Drop for CreditReturn {
    fn drop(&mut self) {
        self.0.recv();
    }
}

impl<J: Send + Sync + 'static> CreditGatedPool<J> {
    /// Construct the pool. `credit_limit` bounds in-flight jobs (chain
    /// backpressure); `queue_capacity` bounds the pool queue. Tuning comes
    /// from [`CreditGatedConfig::default`] — identical to the historical
    /// values (worker cap `2`, floors `1`, refill divisor `2`).
    ///
    /// Panics on zero `queue_capacity`: the inner queue could never hold an
    /// item, hanging submitters. Prefer [`try_new`](Self::try_new) when the
    /// bound comes from configuration or arithmetic rather than a literal.
    #[allow(clippy::needless_pass_by_value)]
    pub fn new<F, Fut>(
        runtime: Arc<dyn WvrRuntime>,
        credit_limit: usize,
        queue_capacity: usize,
        handler: F,
    ) -> Self
    where
        F: Fn(J) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send,
    {
        Self::try_new(runtime, credit_limit, queue_capacity, handler)
            .unwrap_or_else(|refused| panic!("{refused}"))
    }

    /// Fallible form of [`new`](Self::new): zero `queue_capacity` is a typed
    /// [`PoolError`](crate::pool::PoolError)-shaped [`CapacityError`](crate::pool::CapacityError),
    /// never a hung submitter.
    #[allow(clippy::needless_pass_by_value)]
    pub fn try_new<F, Fut>(
        runtime: Arc<dyn WvrRuntime>,
        credit_limit: usize,
        queue_capacity: usize,
        handler: F,
    ) -> Result<Self, crate::pool::CapacityError>
    where
        F: Fn(J) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send,
    {
        Self::try_new_with_config(
            runtime,
            credit_limit,
            queue_capacity,
            handler,
            CreditGatedConfig::default(),
        )
    }

    /// Construct the pool with explicit tuning (same semantics as [`new`](Self::new)).
    ///
    /// Panics on zero `queue_capacity` (see [`new`](Self::new)). Prefer
    /// [`try_new_with_config`](Self::try_new_with_config) for fallible bounds.
    #[allow(clippy::needless_pass_by_value)]
    pub fn new_with_config<F, Fut>(
        runtime: Arc<dyn WvrRuntime>,
        credit_limit: usize,
        queue_capacity: usize,
        handler: F,
        config: CreditGatedConfig,
    ) -> Self
    where
        F: Fn(J) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send,
    {
        Self::try_new_with_config(runtime, credit_limit, queue_capacity, handler, config)
            .unwrap_or_else(|refused| panic!("{refused}"))
    }

    /// Fallible form of [`new_with_config`](Self::new_with_config).
    #[allow(clippy::needless_pass_by_value)]
    pub fn try_new_with_config<F, Fut>(
        runtime: Arc<dyn WvrRuntime>,
        credit_limit: usize,
        queue_capacity: usize,
        handler: F,
        config: CreditGatedConfig,
    ) -> Result<Self, crate::pool::CapacityError>
    where
        F: Fn(J) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send,
    {
        let initial = credit_limit.max(config.min_initial_credit);
        let more_after = (credit_limit / config.refill_divisor.max(1)).max(config.min_refill_batch);
        if more_after > initial {
            return Err(crate::pool::CapacityError {
                what: "credit refill exceeds initial credit",
                got: more_after,
            });
        }
        let (credit, credit_receiver) = flow::try_new(CreditSpec {
            initial,
            more_after,
        })?;
        let receiver = Arc::new(credit_receiver);
        let worker_cap = config.worker_cap.max(1);
        let handler = Arc::new(handler);
        let pool = Arc::new(WorkerPool::try_new(
            runtime,
            worker_cap,
            queue_capacity,
            move |job: J| {
                let receiver = Arc::clone(&receiver);
                let handler = Arc::clone(&handler);
                async move {
                    let _return = CreditReturn(Arc::clone(&receiver));
                    handler(job).await;
                }
            },
        )?);

        Ok(Self {
            pool: Mutex::new(Some(pool)),
            closed: AtomicBool::new(false),
            inflight: AtomicUsize::new(0),
            drain_wake: Notify::new(),
            credit,
            worker_count: worker_cap,
        })
    }

    /// Enqueue a job, bounded by the credit gate (blocks only when credit is
    /// exhausted — the hot path returns immediately otherwise). Fail-fast
    /// instead with [`try_submit`](Self::try_submit).
    ///
    /// Narrower than `WorkerPool::submit` (which only bounds the queue) and
    /// `Limiter::run` (which only bounds concurrency): this gate acquires a
    /// credit token first, then enqueues. Only the closed-check + handle
    /// snapshot run under the pool mutex;
    /// the guard is dropped before the credit gate, so producers no longer
    /// serialize on the mutex while waiting for credit.
    pub async fn submit(&self, job: J) -> Result<(), PoolError> {
        // Count first so `drain` can wait out snapshots; the guard balances
        // the count on every exit (cancel-safe).
        self.inflight.fetch_add(1, Ordering::AcqRel);
        let _in_flight = InFlight { pool: self };
        let pool = {
            let guard = lock(&self.pool);
            if self.closed.load(Ordering::Acquire) {
                return Err(PoolError::Closed);
            }
            let Some(pool) = guard.as_ref() else {
                return Err(PoolError::Closed);
            };
            Arc::clone(pool)
        };
        let permit = self
            .credit
            .acquire_checked()
            .await
            .map_err(|_| PoolError::Closed)?;
        if self.closed.load(Ordering::Acquire) {
            return Err(PoolError::Closed);
        }
        let outcome = pool.submit(job).await;
        match outcome {
            Ok(()) => {
                permit.commit();
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    /// Fail-fast submit: returns `Pool(Full)` immediately when credit is
    /// exhausted or the queue is full, instead of waiting for either.
    /// Same credit release and drain accounting as [`submit`](Self::submit).
    pub async fn try_submit(&self, job: J) -> Result<(), PoolError> {
        self.inflight.fetch_add(1, Ordering::AcqRel);
        let _in_flight = InFlight { pool: self };
        let pool = {
            let guard = lock(&self.pool);
            if self.closed.load(Ordering::Acquire) {
                return Err(PoolError::Closed);
            }
            let Some(pool) = guard.as_ref() else {
                return Err(PoolError::Closed);
            };
            Arc::clone(pool)
        };
        let permit = self.credit.try_acquire().ok_or(PoolError::Full)?;
        if self.closed.load(Ordering::Acquire) {
            return Err(PoolError::Closed);
        }
        let outcome = pool.try_submit(job).await;
        match outcome {
            Ok(()) => {
                permit.commit();
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    /// Whether the credit gate is currently blocking producers.
    #[must_use]
    pub fn is_blocked(&self) -> bool {
        self.credit.is_blocked()
    }

    /// Drain in-flight jobs and shut the pool down (graceful shutdown). The
    /// pool is unusable afterward. Idempotent: concurrent or repeated drains
    /// take the pool at most once and all return after shutdown. Not-yet-
    /// picked-up jobs race `close` (same as every pool): gate no handler on
    /// a one-shot signal it can miss, or `drain` never returns.
    ///
    /// Canonical lifecycle name is `drain` (it waits out in-flight jobs);
    /// `WorkerPool::shutdown` / `Queue::close` call sites read uniformly
    /// against their own types, not this one.
    pub async fn drain(&self) {
        let pool = {
            let mut guard = lock(&self.pool);
            self.closed.store(true, Ordering::Release);
            guard.take()
        };
        // Wake parked credit waiters immediately so they observe `Closed`
        // instead of enqueueing into the pool after `drain` started.
        self.credit.close();
        // Wait out snapshotted submitters (they hold the only other `Arc`s
        // and balance `inflight` on exit, even on cancellation). No new
        // snapshot can be taken past the closed flag + take above. The
        // register-then-check order closes the missed-notification race.
        loop {
            let notified = self.drain_wake.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.inflight.load(Ordering::Acquire) == 0 {
                break;
            }
            notified.await;
        }
        if let Some(pool) = pool {
            match Arc::try_unwrap(pool) {
                Ok(pool) => pool.shutdown().await,
                Err(_) => debug_assert!(
                    false,
                    "in-flight count reached zero but the pool Arc is still shared"
                ),
            }
        }
        // Collect any returns still sitting in the bump channel: every
        // worker has joined, so every completion has sent its bump and no
        // new acquisition can race this fold. The ledger balances exactly.
        self.credit.reclaim();
    }

    /// The number of worker tasks processing jobs.
    #[must_use]
    pub fn worker_count(&self) -> usize {
        self.worker_count
    }

    /// Test-only peek at the credit ledger balance.
    #[cfg(test)]
    pub(crate) fn credit_balance_for_tests(&self) -> isize {
        self.credit.current_credit()
    }
}

impl<J: Send + Sync + 'static> SinkPool for CreditGatedPool<J> {
    type Job = J;
    async fn submit(&self, job: Self::Job) -> Result<(), PoolError> {
        CreditGatedPool::submit(self, job).await
    }
    fn worker_count(&self) -> usize {
        CreditGatedPool::worker_count(self)
    }
    async fn shutdown(self) {
        CreditGatedPool::drain(&self).await;
    }
}

#[cfg(test)]
#[path = "../tests/credit_pool.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/m-credit-pool-race.rs"]
mod m_credit_pool_race_tests;
