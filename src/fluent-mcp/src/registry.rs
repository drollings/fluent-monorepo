//! Source registry: named `Arc<dyn KnowledgeSource>` handles behind
//! one read-heavy map. Same shape as the `memory-plugin` registry
//! (uniform handles, no branching on implementation type), with one
//! deliberate difference: duplicate registration fails closed with
//! `Err` instead of panicking, because node configs come from
//! operators, not programmers. Stays a plain map behind one lock:
//! the keyed/concurrent registries buy double-`Arc` ergonomics
//! against a fail-closed API this size (M15 reuse verdict).

use crate::fanout::OverrunGauge;
use crate::source::KnowledgeSource;
use crate::taxonomy::NodeId;
use common_core::sync::{lock_read, lock_write};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

/// Registry failures: explicit, never a default source.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RegistryError {
    /// Name already registered (config error, not a crash).
    #[error("duplicate source registration: {0}")]
    Duplicate(String),
    /// No source under that node id.
    #[error("unknown source: {0}")]
    Unknown(String),
    /// Empty node identity (backstop for descriptors built before
    /// constructor validation; the constructor owns validation).
    #[error("empty node identity: registration refused")]
    EmptyNode,
}

/// Named knowledge sources for fan-out. Read-heavy: `RwLock<HashMap>`
/// (one lock per lookup, no per-hit locking — hits are owned `Vec`s).
#[derive(Default)]
pub struct SourceRegistry {
    sources: RwLock<HashMap<String, Arc<dyn KnowledgeSource>>>,
    overruns: OverrunGauge,
}

impl std::fmt::Debug for SourceRegistry {
    /// Cardinality only: handles are opaque by design (the
    /// orchestrator never branches on implementation type, and neither
    /// does a debug line).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SourceRegistry")
            .field("len", &self.len())
            .finish()
    }
}

impl SourceRegistry {
    /// Empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self {
            sources: RwLock::new(HashMap::new()),
            overruns: OverrunGauge::new(),
        }
    }

    /// In-flight overrun count: timed-out backends still running
    /// detached. Advisory load signal for operators, never a
    /// serving input (pinned non-gating by test).
    #[must_use]
    pub fn inflight_overruns(&self) -> usize {
        self.overruns.load()
    }

    /// Gauge handle for fan-out waves over this registry.
    pub(crate) fn overrun_gauge(&self) -> OverrunGauge {
        self.overruns.clone()
    }

    /// Register a source under its node id. A duplicate name fails
    /// closed (the operator fixes the config); the first registration
    /// stands. An empty node id fails closed too — the backstop for
    /// descriptors built before constructor validation (the
    /// constructor owns validation; this never lets one through).
    pub fn register(&self, source: Arc<dyn KnowledgeSource>) -> Result<(), RegistryError> {
        if source.node_id().0.trim().is_empty() {
            return Err(RegistryError::EmptyNode);
        }
        let name = source.node_id().0.clone();
        let mut sources = lock_write(&self.sources);
        if sources.contains_key(&name) {
            return Err(RegistryError::Duplicate(name));
        }
        sources.insert(name, source);
        Ok(())
    }

    /// Look up one source by node id. Unknown is an error, never a
    /// silent default (a default source would answer for a KB it never
    /// indexed).
    pub fn get(&self, node: &NodeId) -> Result<Arc<dyn KnowledgeSource>, RegistryError> {
        lock_read(&self.sources)
            .get(&node.0)
            .cloned()
            .ok_or_else(|| RegistryError::Unknown(node.0.clone()))
    }

    /// All registered sources, unordered. Callers that need order sort
    /// by node id themselves (determinism at the call site, not
    /// hidden in the registry).
    pub fn sources(&self) -> Vec<Arc<dyn KnowledgeSource>> {
        lock_read(&self.sources).values().cloned().collect()
    }

    /// Registered source count.
    #[must_use]
    pub fn len(&self) -> usize {
        lock_read(&self.sources).len()
    }

    /// No sources registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
#[path = "../tests/registry.rs"]
mod tests;
