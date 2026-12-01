//! Fan-out cap table: one comparison point for the workspace's seven
//! independent bounds. Each value is re-exported from its source of truth
//! (no mirrored literals), so tuning one layer can never silently desync
//! the table.
//!
//! | Cap | Source | Layer | Independent because |
//! |-----|--------|-------|---------------------|
//! | `MAX_DECISION_OPTIONS` | `decision::MAX_DECISION_OPTIONS` | decision single-token distribution | bounds one call's ballot, not batch size |
//! | `MAX_DECISION_PROMPT_BYTES` | `decision::MAX_DECISION_PROMPT_BYTES` | decision transport guard | truncates one prompt, not pool width |
//! | `MAX_LOGIC_BATCH` | `decision::logic::MAX_LOGIC_BATCH` | logic `decide_all` chunking | bounds one bulk round, not cache or pool size |
//! | `DEFAULT_PARALLELISM_CAP` | `gguf::DEFAULT_PARALLELISM_CAP` | gguf fan-out width ceiling | caps embedding threads, not decision options |
//! | `CACHE_SHARDS` | `embeddings::CACHE_SHARDS` | embedding cache striping | lock tuning only, never hit/miss semantics |
//! | `DEFAULT_CACHE_LIMIT` | `embeddings::DEFAULT_CACHE_LIMIT` | embedding cache total entries | bounds memory, not concurrency |
//! | `DEFAULT_EVICT_BATCH` | (engine row; VRAM/RAM budgets are `Option<u64>`) | residency engine over-budget pass | bounds one eviction pass, not admission budgets |
//!
//! Engine VRAM/RAM budgets themselves are `Option<u64>` (`None` disables
//! eviction); they have no numeric default to re-export, so the engine row
//! documents the per-pass batch bound. Changing any row's value affects
//! only its own layer.

pub use crate::decision::logic::MAX_LOGIC_BATCH;
pub use crate::decision::MAX_DECISION_OPTIONS;
pub use crate::decision::MAX_DECISION_PROMPT_BYTES;
/// Local fan-out ceiling: only with `local-inference` (its source,
/// `gguf::DEFAULT_PARALLELISM_CAP`, is gated too).
#[cfg(feature = "local-inference")]
pub use crate::gguf::DEFAULT_PARALLELISM_CAP;
pub use vector_search::embed::{CACHE_SHARDS, DEFAULT_CACHE_LIMIT};

/// Residency engine per-pass eviction bound. Canonical owner is this table:
/// the engine (`runtime::LlmResidencyEngine`) takes `evict_batch` as a
/// constructor argument and defines no default of its own — tests construct
/// it with `evict_batch = 1`, and every other engine budget is `Option<u64>`
/// (`None` disables eviction) with no numeric default to re-export. Changing
/// this value affects only the over-budget pass width, never admission budgets.
pub const DEFAULT_EVICT_BATCH: usize = 1;
