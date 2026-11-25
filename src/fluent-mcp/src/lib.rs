//! `fluent-mcp` — federated MCP knowledge-base server.
//!
//! Transport, taxonomy, registry, fan-out, and merge over pluggable
//! knowledge sources. This crate never retrieves anything itself and
//! never imports `guidance` or any domain crate: sources implement
//! [`source::KnowledgeSource`] in their own trees and register here.
//! Depends on `common-core` (foundation: envelope types, serve loop,
//! locks, ordering) plus `fluent-wvr`, `fluent-concurrency`, and
//! `fluent-llm` (plus std/third-party `serde`, `serde_json`,
//! `tokio`, `thiserror`).

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

pub mod fanout;
pub mod merge;
pub mod registry;
pub mod server;
pub mod source;
pub mod taxonomy;
pub mod transport;
