//! Knowledge sources: the trait every KB implements, plus two
//! hermetic implementations so the `dyn` boundary is earned from day
//! one (never a speculative single-implementation trait).
//!
//! The guidance adapter lives in the guidance tree (it imports
//! `guidance-core` and therefore cannot live here); these stubs keep
//! the transport, registry, and merge honest without it.

use crate::taxonomy::{NodeId, ProvenanceTag, SourceDescriptor};

/// One ranked hit from one source. Scores are source-local ordinals
/// (rank order is what merges, never cross-corpus magnitudes).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RankedHit {
    /// Stable hit id within the source.
    pub id: String,
    /// Workspace-relative path within the source node.
    pub path: String,
    /// 1-based rank within this source's answer.
    pub rank: usize,
    /// Source-local score (ordinal only, never compared across sources).
    pub score: f64,
    /// Node + path provenance, attached at the source.
    pub provenance: ProvenanceTag,
}

impl RankedHit {
    /// New hit, provenance-tagged at the source.
    #[must_use]
    pub fn new(node: &NodeId, id: &str, path: &str, rank: usize, score: f64) -> Self {
        Self {
            id: id.to_string(),
            path: path.to_string(),
            rank,
            score,
            provenance: ProvenanceTag::new(node.clone(), path),
        }
    }

    /// Re-tag provenance to the serving node (done once, at the
    /// source, never downstream).
    #[must_use]
    pub fn with_node(mut self, node: &NodeId) -> Self {
        self.provenance = ProvenanceTag::new(node.clone(), &self.path);
        self
    }
}

/// What every knowledge base implements. Object-safe by construction
/// (`&self` methods, no generics) so registries hold `Arc<dyn>`.
pub trait KnowledgeSource: Send + Sync {
    /// Node this source answers for.
    fn node_id(&self) -> &NodeId;
    /// What this source covers and can do (agents read this to tell
    /// sources apart).
    fn describe(&self) -> &SourceDescriptor;
    /// Ranked hits, best first. Empty means abstention — an emptied
    /// source contributes a marked abstention downstream, never junk
    /// and never silence mistaken for an error.
    fn search(&self, query: &str, limit: usize) -> Result<Vec<RankedHit>, SourceError>;
}

/// Source failures: transport-level, never content judgments.
/// Content judgments (abstain vs answer) travel as empty-vs-nonempty
/// hit lists, not errors.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SourceError {
    /// Backend unavailable (index locked, DB missing, model down).
    #[error("source unavailable: {0}")]
    Unavailable(String),
}

/// Hermetic canned source: serves fixed hits in fixed order. The
/// fixture half of every merge/fanout test; doubles as the second
/// `dyn` implementation.
#[derive(Debug)]
pub struct InMemorySource {
    descriptor: SourceDescriptor,
    hits: Vec<RankedHit>,
}

impl InMemorySource {
    /// New canned source; hits are re-tagged to the descriptor node.
    #[must_use]
    pub fn new(descriptor: SourceDescriptor, hits: Vec<RankedHit>) -> Self {
        let node = descriptor.node.clone();
        Self {
            descriptor,
            hits: hits.into_iter().map(|h| h.with_node(&node)).collect(),
        }
    }
}

impl KnowledgeSource for InMemorySource {
    fn node_id(&self) -> &NodeId {
        &self.descriptor.node
    }

    fn describe(&self) -> &SourceDescriptor {
        &self.descriptor
    }

    fn search(&self, query: &str, limit: usize) -> Result<Vec<RankedHit>, SourceError> {
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }
        Ok(self.hits.iter().take(limit).cloned().collect())
    }
}

/// Always-abstaining source: the explicit empty arm. Exercises the
/// per-source abstention path (marked abstain, never silence) without
/// needing a failing backend.
#[derive(Debug)]
pub struct EmptySource {
    descriptor: SourceDescriptor,
}

impl EmptySource {
    /// New abstaining source.
    #[must_use]
    pub fn new(descriptor: SourceDescriptor) -> Self {
        Self { descriptor }
    }
}

impl KnowledgeSource for EmptySource {
    fn node_id(&self) -> &NodeId {
        &self.descriptor.node
    }

    fn describe(&self) -> &SourceDescriptor {
        &self.descriptor
    }

    fn search(&self, _query: &str, _limit: usize) -> Result<Vec<RankedHit>, SourceError> {
        Ok(Vec::new())
    }
}

#[cfg(test)]
#[path = "../tests/source.rs"]
mod tests;
