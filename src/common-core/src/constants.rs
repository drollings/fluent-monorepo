//! Cross-crate magic numbers (size caps and serde helpers).
//!
//! HNSW tuning (`MAX_KNN_CANDIDATES`, `DEFAULT_HNSW_THRESHOLD`,
//! `HnswParams`) intentionally lives in `vector-search::hnsw`, the single
//! source every call site reads — not here. Removed here to delete the
//! value-identical cross-crate shim (see `vector-search/src/hnsw.rs`).

pub const MAX_VALUE_LEN: usize = 128;
pub const MAX_FILE_SIZE: usize = 100 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 100;

/// Maximum accepted MCP request payload size, in bytes.
pub const MAX_MCP_REQUEST_SIZE: usize = 10 * 1024 * 1024;

/// Serde default helper that returns `true`.
pub const fn default_true() -> bool {
    true
}
