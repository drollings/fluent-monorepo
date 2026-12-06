//! fluent-dag: pure dependency graphs, topological sorting,
//! capability-narrowing resolution, hierarchy closure, and checkpointed step
//! graphs. This crate is intentionally free of async and control-plane
//! dependencies; workflow middleware lives in `fluent-wvr`.
#![forbid(unsafe_code)]

pub mod checkpointed;
pub(crate) mod closure;
pub mod dep_graph;
pub mod error;
pub mod hierarchy;
pub(crate) mod narrowing;
pub mod resolver;
pub mod target;
pub mod type_inference;
pub mod version;
pub mod yamake_loader;

#[cfg(test)]
#[path = "../tests/mod.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/scan_sort_equiv.rs"]
mod scan_sort_equiv_tests;
