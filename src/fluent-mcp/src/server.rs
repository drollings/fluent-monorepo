//! Federated serving entry point: one registry, one budget set, one
//! fan-out + merge path. The server owns no retrieval — sources
//! retrieve, the registry names them, fan-out consults them, merge
//! orders them. Transport renders the answers; guidance registers
//! its nodes here (the guidance adapter lives in the guidance tree,
//! never here).

use crate::fanout::{fan_out, FanoutBudgets, SourceOutcome};
use crate::merge::{merge, MergedHit};
use crate::registry::{RegistryError, SourceRegistry};
use crate::source::KnowledgeSource;
use crate::taxonomy::{NodeId, Scope, SourceDescriptor};
use common_core::sort::sorted_by_vec;
use std::sync::Arc;

/// One federated knowledge-base server: the registry of sources plus
/// the budgets every fan-out runs under. Single-node serving is the
/// one-source case of the same path — no second serving shape for
/// M7 to delete later.
#[derive(Debug, Default)]
pub struct Server {
    registry: SourceRegistry,
    budgets: FanoutBudgets,
}

impl Server {
    /// Empty server with default budgets.
    #[must_use]
    pub fn new() -> Self {
        Self {
            registry: SourceRegistry::new(),
            budgets: FanoutBudgets::default(),
        }
    }

    /// Empty server with explicit budgets.
    #[must_use]
    pub fn with_budgets(budgets: FanoutBudgets) -> Self {
        Self {
            registry: SourceRegistry::new(),
            budgets,
        }
    }

    /// Register one source under its node id. Duplicates fail closed
    /// (operator config error, never a crash, never a silent swap).
    pub fn register(&self, source: Arc<dyn KnowledgeSource>) -> Result<(), RegistryError> {
        self.registry.register(source)
    }

    /// The registry this server fans out over.
    #[must_use]
    pub fn registry(&self) -> &SourceRegistry {
        &self.registry
    }

    /// The budgets this server fans out under.
    #[must_use]
    pub fn budgets(&self) -> &FanoutBudgets {
        &self.budgets
    }

    /// In-flight overrun count from the registry: timed-out backends
    /// still running detached. Advisory for operators, never a
    /// serving input.
    #[must_use]
    pub fn inflight_overruns(&self) -> usize {
        self.registry.inflight_overruns()
    }

    /// Query every in-scope source: one outcome per source, node-id
    /// order, emptied sources as marked abstentions.
    pub async fn search(
        &self,
        query: &str,
        scope: &Scope,
    ) -> Result<Vec<SourceOutcome>, RegistryError> {
        fan_out(&self.registry, scope, query, &self.budgets).await
    }

    /// Query and rank-merge: fan-out, then RRF over positions times
    /// the node-proximity prior. Abstentions travel beside the merge
    /// (re-query [`search`](Self::search) for the per-source gate
    /// results), never as silence.
    pub async fn search_merged(
        &self,
        query: &str,
        scope: &Scope,
        current: &NodeId,
        dependencies: &[NodeId],
    ) -> Result<Vec<MergedHit>, RegistryError> {
        let outcomes = self.search(query, scope).await?;
        Ok(merge(&outcomes, current, dependencies))
    }

    /// Source metadata for tool listings: what is registered, in
    /// node-id order, so agents always tell sources apart. Pure
    /// registry read — never retrieval.
    #[must_use]
    pub fn describe(&self) -> Vec<SourceDescriptor> {
        let descriptors: Vec<SourceDescriptor> = self
            .registry
            .sources()
            .iter()
            .map(|source| source.describe().clone())
            .collect();
        sorted_by_vec(descriptors, |a, b| a.node.0.cmp(&b.node.0))
    }
}

#[cfg(test)]
#[path = "../tests/server.rs"]
mod tests;
