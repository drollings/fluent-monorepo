//! LLM-domain constants — the single owner.
//!
//! Moved verbatim from `common_core::constants`: `MAX_EMBEDDING_DIMENSIONS`
//! (the embedding width every provider and HNSW store agrees on) and the
//! three request-budget defaults (`DEFAULT_TOTAL_TIMEOUT`,
//! `DEFAULT_IDLE_TIMEOUT`, `DEFAULT_RETRY_INTERVAL_S`) that every
//! router serde default and dispatch call site reads. Generic caps
//! (`MAX_VALUE_LEN`, `MAX_FILE_SIZE`, `MAX_JSON_DEPTH`,
//! `MAX_MCP_REQUEST_SIZE`, `default_true`) stay in `common-core`; the HNSW
//! vocabulary (`MAX_KNN_CANDIDATES`, `DEFAULT_HNSW_THRESHOLD`, `HnswParams`)
//! is canonically owned by `search_vector::hnsw` (the former
//! `common_core::constants` shims were removed once all call sites moved).
//! ONNX tuning
//! (`DEFAULT_ONNX_LIMITER_CAP`, `DEFAULT_ONNX_THREADS`) lives in the router.
//!
//! These are task-value budgets (context width, wall-clock budgets, retry
//! cadence), not producer confidence. Retunes are validated by the suites
//! that consume these values, not by a locked-value assert (no gate reads
//! the raw numbers — pinning them would block retunes without proving
//! correctness).

/// Maximum embedding dimensions every provider and HNSW store agrees on.
pub const MAX_EMBEDDING_DIMENSIONS: usize = 4_096;

/// Canonical per-dispatch wall-clock budget for a full LLM request.
/// `RoutingTarget` (serde) and `ModelEntry` (serde) both read this constant.
/// Single home is [`crate::timeouts::TotalBudget`]; this alias keeps the
/// existing path working unchanged.
pub const DEFAULT_TOTAL_TIMEOUT: std::time::Duration = crate::timeouts::TotalBudget::DURATION;
/// Canonical per-chunk idle budget for a streaming LLM response.
pub const DEFAULT_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// Canonical base interval between retries (seconds).
pub const DEFAULT_RETRY_INTERVAL_S: u64 = 1;
