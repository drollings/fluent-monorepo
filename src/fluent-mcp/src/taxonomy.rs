//! Knowledge-base taxonomy: nodes, descriptors, scopes, provenance.
//!
//! Pure data + serde. No I/O, no retrieval, no model. A federation is
//! a set of [`FederationNode`]s; each node exposes one or more
//! [`SourceDescriptor`]s (kind + languages + embedding backend +
//! root). Agents always see which source an answer came from through
//! [`ProvenanceTag`].

use std::fmt::{Display, Formatter};

/// One knowledge-base node: a repository root with its own index.
/// Newtype so node identities never confuse with paths or names.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct NodeId(pub String);

impl NodeId {
    /// New node identity (must be non-empty; enforced at construction).
    ///
    /// Total only: callers pass names proven non-empty (literals, or
    /// inputs validated just above). Fallible contexts use `try_new`.
    #[must_use]
    pub fn new(name: &str) -> Self {
        debug_assert!(!name.is_empty(), "node id must name the node");
        Self(name.to_string())
    }

    /// Fallible node identity: empty and whitespace-only names fail
    /// closed instead of panicking, so operator-supplied input maps
    /// to a typed error at the boundary.
    pub fn try_new(name: &str) -> Result<Self, TaxonomyError> {
        if name.trim().is_empty() {
            return Err(TaxonomyError::EmptyNode);
        }
        Ok(Self(name.to_string()))
    }
}

impl Display for NodeId {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// What one registered source covers and can do. Agents read this to
/// tell sources apart: distinct features per source, never a merged
/// blur.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SourceDescriptor {
    /// Owning node.
    pub node: NodeId,
    /// Human name for this source within the node.
    pub name: String,
    /// Workspace-relative root this source answers for.
    pub root: String,
    /// KB kinds served (`code`, `doc-store`, `federated`).
    pub kinds: Vec<String>,
    /// Languages indexed (`rust`, `c`, `cpp`, …).
    pub languages: Vec<String>,
}

impl SourceDescriptor {
    /// New descriptor; fails closed on an empty root, kind list, or
    /// node identity. The constructor is the single validation home:
    /// the registry backstops descriptors built before this check.
    pub fn new(node: NodeId, root: &str, kinds: Vec<String>) -> Result<Self, TaxonomyError> {
        if node.0.trim().is_empty() {
            return Err(TaxonomyError::EmptyNode);
        }
        if root.is_empty() {
            return Err(TaxonomyError::EmptyRoot);
        }
        if kinds.is_empty() {
            return Err(TaxonomyError::NoKinds);
        }
        Ok(Self {
            name: root.to_string(),
            node,
            root: root.to_string(),
            kinds,
            languages: Vec::new(),
        })
    }

    /// Builder-style languages (still validated at `new`).
    #[must_use]
    pub fn with_languages(mut self, languages: Vec<String>) -> Self {
        self.languages = languages;
        self
    }
}

/// A federation node: one repository root plus its sources.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FederationNode {
    /// Node identity.
    pub id: NodeId,
    /// Absolute workspace root (validated by the registrar, not here).
    pub root: String,
    /// Sources served from this node.
    pub sources: Vec<SourceDescriptor>,
}

/// Query scope: which nodes a fan-out may consult.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Scope {
    /// Every registered node.
    All,
    /// Exactly one node, whole tree.
    Node(NodeId),
    /// One path-prefix subtree of one node.
    Subtree {
        /// Owning node.
        node: NodeId,
        /// Workspace-relative prefix (no leading `./`).
        prefix: String,
    },
}

impl Scope {
    /// All nodes.
    #[must_use]
    pub fn all() -> Self {
        Self::All
    }

    /// One whole node.
    #[must_use]
    pub fn node(node: NodeId) -> Self {
        Self::Node(node)
    }

    /// One subtree of one node.
    #[must_use]
    pub fn subtree(node: NodeId, prefix: &str) -> Self {
        Self::Subtree {
            node,
            prefix: prefix.trim_start_matches("./").to_string(),
        }
    }

    /// Whether `path` (workspace-relative) under `node` is in scope.
    /// Pure prefix match — no filesystem access, never a guess.
    #[must_use]
    pub fn covers(&self, node: &NodeId, path: &str) -> bool {
        match self {
            Self::All => true,
            Self::Node(id) => id == node,
            Self::Subtree { node: id, prefix } => {
                id == node && (path == prefix || path.starts_with(&format!("{prefix}/")))
            }
        }
    }
}

/// Provenance tag: every hit carries its node + source path end to
/// end (render, citations, MCP envelope), so agents can always tell
/// sources apart.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProvenanceTag {
    /// Source node.
    pub node: NodeId,
    /// Workspace-relative path within that node.
    pub source_path: String,
}

impl ProvenanceTag {
    /// New tag.
    #[must_use]
    pub fn new(node: NodeId, source_path: &str) -> Self {
        Self {
            node,
            source_path: source_path.to_string(),
        }
    }
}

impl Display for ProvenanceTag {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.node, self.source_path)
    }
}

/// Taxonomy construction failures (fail-closed, never defaults).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TaxonomyError {
    /// Root must name a subtree.
    #[error("source root must not be empty")]
    EmptyRoot,
    /// At least one KB kind is required.
    #[error("source must declare at least one kind")]
    NoKinds,
    /// Node identity must name the node.
    #[error("node identity must not be empty")]
    EmptyNode,
}

#[cfg(test)]
#[path = "../tests/taxonomy.rs"]
mod tests;
