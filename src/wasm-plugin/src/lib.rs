//! Indexed FlatBuffers WASM plugin workspace.
//!
//! A generic WASM execution plane: content-hash plugin pool, FlatBuffers IPC,
//! and a `fluent-dag`-backed workspace of `fluent-wvr` work units that can
//! be revised (units, wiring, dependencies) at runtime without stopping
//! in-flight execution. Host-enforced budgets only; guest-reported numbers
//! are untrusted input.

#![forbid(unsafe_code)]

pub mod executor;
pub mod generated;
pub mod graph;
pub mod ipc;
pub mod node;
pub mod pool;
pub mod runtime;
pub mod snapshot;

#[cfg(test)]
#[path = "tests/manifest.rs"]
mod manifest_tests;
