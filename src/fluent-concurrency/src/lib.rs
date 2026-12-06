#![forbid(unsafe_code)]

//! Module map: execute (`pool`, `batch`), coordinate (`scope`, `flow`,
//! `credit_pool`, `feed_worker`, `affinity`, `queue`), signal (`stream`,
//! `close`), cache (`cache`), runtime seam (`runtime`), capabilities
//! (`capability`, `io`), per-thread reuse (`thread_resource`). Queue homes:
//! both async shells live under `pool::` (`Queue`, `PriorityQueue`);
//! `queue::` holds the sync `PriorityOrder`. Retry math, lock helpers,
//! and the fallback ladder live in `common-core` and `fluent-wvr` —
//! import them there, never through here. See `doc/fluent-concurrency/USAGE.md`.

/// Session-aware priority boosting over `PriorityResultPool`.
pub mod affinity;
/// Supervision batches: `SupervisedBatch` failure containment.
pub mod batch;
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
#[cfg(test)]
#[path = "../tests/ladder.rs"]
mod ladder_composition_tests;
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
/// Production/test runtime seam.
pub mod runtime;
/// Structured concurrency scopes.
pub mod scope;
/// Sticky cross-crate cancellation signal.
pub mod stream;
/// Per-thread resource reuse.
pub mod thread_resource;

use std::sync::{Arc, OnceLock};

/// Returns the shared `Arc<dyn WvrRuntime>` wrapping the production Tokio runtime.
///
/// Prefer this seam over `tokio::spawn` so tests can substitute a fake.
pub fn tokio_runtime() -> Arc<dyn fluent_wvr::WvrRuntime> {
    static SINGLETON: OnceLock<Arc<dyn fluent_wvr::WvrRuntime>> = OnceLock::new();
    Arc::clone(SINGLETON.get_or_init(|| Arc::new(runtime::tokio::TokioRuntime)))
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
