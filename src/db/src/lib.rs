#![forbid(unsafe_code)]

//! # fluent-db — the canonical database-access layer for the workspace
//!
//! **The DB principle**: a single database-access crate owns *connection
//! lifecycle* (open/pool/checkout), *statement execution* (typed query/execute,
//! transactions, batching, retry classification), *schema lifecycle* (DDL init,
//! idempotent migrations, versioning), *reusable store shapes* (single-connection
//! store, pooled store, and TTL/LRU cache store), and *the capability-gated
//! async surface* (the successor to `DbCapability`).
//! (HNSW-backed vector stores live in `search-vector`, which composes this
//! crate's connection and query primitives.)
//!
//! Domain semantics — what a "node", "session", "ledger entry", "query cache row",
//! or "workflow chart" *is* — stay in the consumer crate. `fluent-db` is generic,
//! composable, and polymorphic: its components implement the `fluent-wvr`
//! `WvrComponent`/`WvrWorkUnit` surface where orchestration needs them, and it composes
//! `tokio` (`Semaphore`, `spawn_blocking`) and `common-core` primitives rather
//! than re-implementing them.
//!
//! ## Import boundary (D2)
//!
//! `fluent-db` may import `common-core` (with `sqlite` feature), `fluent-wvr`,
//! `tokio`, `rusqlite`, `serde`, `thiserror`, `tracing`, and the weight-free
//! `fluent-types` row-mapper leaf (`NodeId`, `KnnHit`). It
//! must NOT import `fluent-concurrency`, `guidance`, `coral`,
//! `fluent-router`, `search-vector`, `knowledge`, `rdf`,
//! or `wasm_ipc`. The dependency direction is **acyclic**:
//! `fluent-concurrency` re-exports `fluent-db::capability::DbCapability`
//! behind its `db` feature (never the reverse), and the capability-gating
//! primitives (`CURRENT_CAPS`, `check_capability`, `CapabilityError`) live in
//! `fluent-wvr` so both crates read the same task-local.
//!
//! ## Raw SQLite mechanics live here
//!
//! `fluent_db::sqlite` is the canonical home of the *raw* SQLite helpers
//! (`open_wal`, `open_in_memory`, `open_shared_in_memory`, `run_batch`,
//! `in_clause`, `is_unique_violation`). `fluent-db` is both the
//! mechanics layer (these functions) and the policy layer (pooling, typing,
//! orchestration) above it. The previous home, `common-core::sqlite`, was
//! removed after callers migrated.
//!
//! ## Zero-cost and optional
//!
//! The rusqlite surface is feature-gated on `sqlite` (default-on). A consumer
//! that only wants pools/scope/batch pays nothing for the database layer.

#[cfg(feature = "sqlite")]
pub mod cache;
#[cfg(feature = "sqlite")]
pub mod capability;
#[cfg(feature = "sqlite")]
pub mod embedding_cache;
/// Workspace-wide database error taxonomy. Always available (the `Sqlite`
/// variant itself stays behind `sqlite`); HNSW-only consumers compose this
/// without any database weight.
pub mod error;
#[cfg(feature = "sqlite")]
pub mod migrate;
#[cfg(feature = "sqlite")]
pub mod outbox;
#[cfg(feature = "sqlite")]
pub mod pool;
#[cfg(feature = "sqlite")]
pub mod query;
#[cfg(feature = "sqlite")]
pub mod sqlite;
#[cfg(feature = "sqlite")]
pub mod store;

#[cfg(feature = "sqlite")]
#[allow(deprecated)]
pub use sqlite::{
    in_clause, in_clause_or_null, is_unique_violation, open_in_memory, open_shared_in_memory,
    open_wal, quote_ident, run_batch,
};

#[cfg(all(test, feature = "sqlite"))]
#[path = "../tests/mod.rs"]
mod tests;
