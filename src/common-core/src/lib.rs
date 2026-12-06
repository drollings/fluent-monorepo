#![forbid(unsafe_code)]

//! common-core: Zero-domain generic utility crate (hashing, formatting, I/O,
//! shell, metrics, string utilities, watchdogs, time helpers, sync→async
//! runtime bridging).
//!
//! # Consolidation contract
//!
//! `common-core` is the only permitted **zero-domain** crate in the workspace.
//! It must NOT import any `guidance-*` / `coral-*` / `fluent-*` / `dag` crate.
//! Domain logic — anything that knows what a "node", "session", "target",
//! "embedding", or "WASM plugin" is — belongs in its respective domain crate,
//! not here. The sole exceptions are generic storage backends (`rusqlite`
//! behind the `sqlite` feature) and generic data utilities (hashing, I/O,
//! strings, formatting, metrics, drift, interner, watchdogs).
//!
//! # Promotion threshold
//!
//! A cross-crate utility is promoted here once it has **two or more
//! consumers**. Single-consumer items stay in their domain crate until a
//! second consumer appears — at which point the *second* consumer moves to
//! the shared home rather than copying the first consumer's implementation.
//! No speculative promotion: one live consumer never justifies a shared
//! primitive.
pub mod blob_spec;
pub mod cache;
pub mod calibration;
pub mod capacity;
pub mod checksum;
pub mod cite;
pub mod score;
pub mod telemetry;

pub use cache::{
    ArcLoadCache, Budget, CacheAdmission, CacheIdentity, LoadCache, TtlPolicy, eviction_order,
    eviction_score, frame_parts,
};
// Deprecated shims (migration pending): re-exported with an explicit
// allow so the deprecation fires at downstream use sites, not here.
#[cfg(feature = "async-runtime")]
pub use cache::evict_until_fit;
#[allow(deprecated)]
pub use cache::{EmbeddingContentKey, ModelRequestKey};

#[cfg(feature = "fs")]
pub mod config;
pub mod constants;
pub mod drift;
pub mod duration_ms;
pub mod envelope;
pub mod error;
pub mod error_context;
pub mod format;
pub mod golden;
pub mod hash;
#[cfg(feature = "http")]
pub mod http;
pub mod interner;
pub mod io;
pub mod jsonrpc;
pub mod label_match;
pub mod metrics;
pub mod path;
pub mod prelude;
pub mod registry;
pub mod retry;
pub mod shell;
pub mod shell_parser;
pub mod sort;
pub mod string;
pub mod sync;
pub use sync::{lock, lock_read, lock_write};
pub mod time;
#[cfg(feature = "fs")]
pub mod walk;
pub mod watchdog;

#[cfg(feature = "fs")]
pub use config::{find_hierarchical, home_or_dot, load_json, load_json_or_default};
pub use constants::{MAX_FILE_SIZE, MAX_JSON_DEPTH, MAX_VALUE_LEN, default_true};
pub use drift::BitSetDrift;
pub use error::IoError;
#[cfg(feature = "sqlite")]
pub use error::SqliteError;
pub use error_context::{ErrorContext, HeapErrorContext};
pub use format::{
    Column, Table, escape_markdown_cell, format_csv, format_json, format_size, parse_size,
    render_markdown_table,
};
pub use hash::{
    BatchHashResult, FileVerification, HashAlgorithm, HashState, blake3_hash, blake3_hex,
    content_hash_with_model, fnv1a64, hash_batch, hash_file, hex_encode, sha256_digest,
    sha256_file, sha256_hex, sha256_str, uuid_v4, verify_sha256_file,
};
pub use interner::CapabilityInterner;
pub use io::{
    ensure_dir, ensure_dir_or_panic, make_path_absolute, mtime, read_file_alloc,
    read_file_alloc_err, read_file_alloc_opt, read_file_alloc_result, read_to_string_err,
    resolve_path, strip_path_prefix, write_atomic,
};
pub use jsonrpc::{
    JsonRpcError, JsonRpcHandler, JsonRpcRequest, JsonRpcResponse, METHOD_NOT_FOUND,
    method_not_found, serve_stdio,
};
pub use metrics::LatencyHistogram;
pub use path::{
    collapse_separators, file_name_lexical, is_absolute_lexical, normalize_lexical,
    normalize_std_path, parent_lexical,
};
pub use registry::{ConcurrentRegistry, KeyedRegistry};
#[cfg(feature = "async-runtime")]
pub use retry::PollWithBackoff;
pub use retry::{PollResult, Retryable, backoff_ms, capped_backoff_ms, capped_exp_backoff_ms};
#[cfg(feature = "async-runtime")]
pub use retry::{retry_async, retry_async_with_sleep, retry_with_retryable};
#[cfg(feature = "async-runtime")]
pub mod runtime;
#[cfg(feature = "async-runtime")]
#[allow(deprecated)]
pub use runtime::block_on_shared;
#[cfg(feature = "async-runtime")]
pub use runtime::{BridgeError, block_on, block_on_blocking_thread, block_on_checked};
pub use shell::{CommandOutput, run_capture, run_command, run_shell_capture, shell_cmd};
pub use sort::{dedup_sorted, sorted_by_vec, sorted_vec};
pub use string::{
    AnsiStripper, IdentifierKind, STOP_WORDS, ascii_alnum_tokens, collapse_whitespace,
    contains_any, contains_any_word, contains_ident_word, contains_ignore_case, contains_word,
    detect_identifier_kind, extract_tag, filter_unsafe_chars, find_subseq, first_comment_line,
    first_sentence, has_extension, is_path_token, looks_like_identifier, lower_into, slugify,
    strip_boilerplate, strip_nl_prefix, trim_left, trim_right, truncate_at_sentence,
};
pub use time::{now_ns, now_secs};
#[cfg(feature = "fs")]
pub use walk::{
    BINARY_CONTROL_CHAR_RATIO, BINARY_SNIFF_BYTES, SOURCE_EXTENSIONS, SkipReason, WalkEntry,
    WalkFilter, collect_extensions, should_skip_dir, sniff_is_binary, walk_files,
    walk_files_filtered,
};
pub use watchdog::{
    BudgetWatchdog, RepetitionWatchdog, WallClockWatchdog, WatchdogEvent, WatchdogEventType,
    WatchdogSet,
};
