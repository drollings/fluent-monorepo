//! Text-searched LLM tool library over the WASM plugin workspace.
//!
//! Selection composes `fluent-llm` decision procedures (descent + rerank);
//! execution composes the `fluent-wasm-plugin` workspace. Index entries are
//! human/tool-registered task-value artifacts, never confidence-derived.

#![forbid(unsafe_code)]

pub mod execution;
pub mod recall;
pub mod selection;

#[cfg(test)]
#[path = "tests/manifest.rs"]
mod manifest_tests;
