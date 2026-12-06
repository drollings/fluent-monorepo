#![forbid(unsafe_code)]

//! Module map: execute (`pool`, `batch`), coordinate (`scope`, `flow`,
//! `credit_pool`, `feed_worker`, `affinity`, `queue`), signal (`stream`,
//! `close`, `sync`), cache (`cache`), runtime shims (`runtime`, `retry`,
//! `ladder`, `capability`, `io`, `thread_resource`). Queue homes: both
//! async shells live under `pool::` (`Queue`, `PriorityQueue`); `queue::`
//! holds the sync `PriorityOrder`. See `doc/fluent-concurrency/USAGE.md`.

/// Supervision batches: `SupervisedBatch` failure containment.
pub mod batch;
/// Session-aware priority boosting over `PriorityResultPool`.
pub mod affinity;
// The `capability` module provides the concrete Fs/Net capability tokens and
// the `io` module the gated fs/net engines behind them; both are available
// without the `db` feature so non-DB consumers pay nothing for the database
// layer. Only `io::db` and `capability::capability_set_with_db` sit behind
// `db` (they compose `fluent-db`).
pub mod capability;
/// Intra-crate close/wake primitive (`CloseWaker`); cross-crate signal is `stream`.
pub mod close;
/// Credit-gated worker pool over `flow` + `WorkerPool`.
pub mod credit_pool;
/// Credit-gated background feed worker.
pub mod feed_worker;
/// Credit-flow channel backpressure primitive.
pub mod flow;
/// Capability-gated fs/net engines.
pub mod io;
/// Re-export shim: `first_accept_in_order` lives in `fluent-wvr`.
pub mod ladder;
// The LLM protocol types (`ChatMessage`, `LlmConfig`, `LlmError`, `LlmTask`,
// `LlmQueueConfig`) and `LlmRequestQueue` are owned by
// `fluent_llm::protocol` — a thin wrapper over this crate's generic
// `ResultPool`. Import LLM queue types from `fluent_llm`, never from here.
// The generic executor (`pool::ResultPool`, `stream::StreamAbort`,
// `runtime::TestRuntime`) stays and is composed by the protocol owner.
pub mod cache;
/// Bounded pools, queues, limiter, and pool traits.
pub mod pool;
/// Sync ordering (`PriorityOrder`) + async shell (`PriorityQueue`, canonical path `pool::PriorityQueue`).
pub mod queue;
pub(crate) mod queue_core;
/// Test-only reconnect/backfill sketch: no production consumer exists,
/// and its `enqueue`-on-full-feed drop is lossy, so it must not ship as
/// public API. Exercised by its own tests. Promotion checklist: a real
/// consumer, drop accounting on every path, a backpressure contract row
/// in USAGE, and ARCH table entry before the `pub` moves.
#[cfg(test)]
pub mod reconnect;
/// Re-export shim: retry math lives in `common-core`.
pub mod retry;
/// Production/test runtime seam.
pub mod runtime;
/// Structured concurrency scopes.
pub mod scope;
/// Sticky cross-crate cancellation signal.
pub mod stream;
/// Poison-safe lock helpers (re-exported from `common-core`).
pub mod sync;
/// Per-thread resource reuse.
pub mod thread_resource;

use std::sync::Arc;

/// Returns a new `Arc<dyn WvrRuntime>` wrapping the production Tokio runtime.
///
/// Prefer this seam over `tokio::spawn` so tests can substitute a fake.
pub fn tokio_runtime() -> Arc<dyn fluent_wvr::WvrRuntime> {
    Arc::new(runtime::tokio::TokioRuntime)
}
#[cfg(test)]
#[path = "../tests/mod.rs"]
mod e2e_tests;

#[cfg(test)]
#[path = "../tests/characterization.rs"]
mod characterization_tests;

#[cfg(test)]
#[path = "../tests/affinity_calibration.rs"]
mod affinity_calibration_tests;
