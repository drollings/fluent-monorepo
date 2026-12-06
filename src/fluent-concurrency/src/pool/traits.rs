//! Pool error and control-plane pool traits (AFIT, generic, zero-cost).
//!
//! Re-exported through the `pool` facade so the stable
//! `fluent_concurrency::pool::{PoolError, SinkPool, RequestPool,
//! PriorityRequestPool}` paths keep resolving.

use thiserror::Error;

use super::result::ResultPoolError;

/// Errors returned by `Queue` and `WorkerPool` operations.
#[derive(Error, Debug, Clone, PartialEq)]
pub enum PoolError {
    #[error("queue is full")]
    Full,
    #[error("queue is closed")]
    Closed,
}

/// Refused bounded construction: zero capacity can never hold an item,
/// so constructors fail instead of building a pool that hangs submitters.
#[derive(Error, Debug, Clone, PartialEq)]
#[error("{what} capacity must be non-zero, got {got}")]
pub struct CapacityError {
    /// Which bound refused (`"queue"`, `"cache"`, `"feed"`, …).
    pub what: &'static str,
    /// The rejected capacity.
    pub got: usize,
}

impl From<CapacityError> for String {
    fn from(error: CapacityError) -> Self {
        error.to_string()
    }
}

// ─── Pool trait family (generic, zero-cost) ─────────────────────────────────
// Plain `fn ... -> impl Future<Output = ...> + Send` (no `async_trait`
// crate, no hidden `Box`). These are control-plane traits (not hot-loop per-item
// dispatch) and are deliberately **not** object-safe; pools are used
// monomorphized via generics so the submit path stays zero-cost/inlinable
// per `doc/fluent-wvr/USAGE.md` ("dyn at request boundary, concrete in tight loop").
// See `doc/fluent-concurrency/USAGE.md` (no `async_trait` rule).
// The `+ Send` on every future is load-bearing: generic async callers must
// be able to `tokio::spawn` submissions, so the bound is on the trait,
// not inferred per spawn site.

/// Fire-and-forget pool — `WorkerPool` and `CreditGatedPool`.
///
/// `submit` enqueues without a per-job response channel (no `oneshot` alloc).
pub trait SinkPool {
    type Job: Send + 'static;
    fn submit(&self, job: Self::Job) -> impl Future<Output = Result<(), PoolError>> + Send;
    fn worker_count(&self) -> usize;
    fn shutdown(self) -> impl Future<Output = ()> + Send;
}

/// Request/response pool — `ResultPool` (one `oneshot` per submit).
pub trait RequestPool {
    type Job: Send + Sync + 'static;
    type Output: Send + 'static;
    type Error: Send + 'static;
    fn submit(
        &self,
        job: Self::Job,
    ) -> impl Future<Output = Result<Self::Output, ResultPoolError<Self::Error>>> + Send;
    fn submit_with_abort(
        &self,
        job: Self::Job,
        abort: Option<crate::stream::StreamAbort>,
    ) -> impl Future<Output = Result<Self::Output, ResultPoolError<Self::Error>>> + Send;
    fn worker_count(&self) -> usize;
    fn shutdown(self) -> impl Future<Output = ()> + Send;
}

/// Priority-ordered request/response pool — `PriorityResultPool`.
pub trait PriorityRequestPool {
    type Job: Send + Sync + 'static;
    type Output: Send + 'static;
    type Error: Send + 'static;
    fn submit(
        &self,
        job: Self::Job,
        priority: i32,
    ) -> impl Future<Output = Result<Self::Output, ResultPoolError<Self::Error>>> + Send;
    fn submit_with_abort(
        &self,
        job: Self::Job,
        priority: i32,
        abort: Option<crate::stream::StreamAbort>,
    ) -> impl Future<Output = Result<Self::Output, ResultPoolError<Self::Error>>> + Send;
    fn worker_count(&self) -> usize;
    fn shutdown(self) -> impl Future<Output = ()> + Send;
}
