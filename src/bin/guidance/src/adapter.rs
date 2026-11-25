//! Single-node guidance adapter: one workspace + its DB as a federated
//! knowledge source, plus the serving logic the MCP shell delegates to.
//!
//! The adapter owns the recall step end to end (plan → policy →
//! `run_recall_with_policy` → confinement filter). `mcp.rs` keeps the
//! JSON-RPC shell, toolset gating, argument parsing, and presentation
//! assembly. The [`KnowledgeSource`] impl projects the same recall to
//! [`RankedHit`]s for federation; cross-node contrast rendering lives
//! here too ([`explain_contrast`]), composing the shared LOD layout in
//! `fluent-knowledge` with the canonical keys in `guidance-core`'s
//! resolver — juxtaposition only, never synthesis.

use std::path::PathBuf;
use std::sync::Arc;

use fluent_mcp::registry::{RegistryError, SourceRegistry};
use fluent_mcp::source::{KnowledgeSource, RankedHit, SourceError};
use fluent_mcp::taxonomy::{NodeId, SourceDescriptor, TaxonomyError};
use fluent_wvr::WvrWorkUnit;
use guidance_core::query::db_storage::GuidanceDbStorage;
use guidance_core::query::hybrid::plan_from_query;
use guidance_core::query::ingest::LazyNlp;
use guidance_core::query::planner::QueryPlanner;
use guidance_core::query::recall::{run_recall_with_policy, RecallError, RecallPolicy, SearchMode};
use guidance_core::query::resolve::ResolvableSymbol;
use guidance_core::query::search_db::GuidanceSearchDb;
use guidance_core::search_types::{EntityMetadata, SearchHit, SearchPlan};
use guidance_core::sync_engine::absolute_or;

/// Registration failures: fail closed, never a default node. A bad
/// node config is an operator error with a name, not a crash and not
/// a silent fallback to some other KB.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AdapterError {
    /// Node names identify provenance end to end; empty names are refused.
    #[error("node name must not be empty")]
    EmptyNode,
    /// Descriptor construction failed (empty root, no kinds).
    #[error("bad source descriptor: {0}")]
    BadDescriptor(String),
    /// The workspace root did not absolutize (unreadable working
    /// directory): refuse rather than compare a relative root.
    #[error("workspace root is not absolute: {0}")]
    NonAbsoluteRoot(String),
    /// Another node already answers for this root: registering a
    /// second one would leak paths across nodes.
    #[error("workspace root already registered: {0}")]
    DuplicateRoot(String),
    /// The registry refused (duplicate node id).
    #[error("registry refused: {0}")]
    Registry(String),
}

impl From<TaxonomyError> for AdapterError {
    fn from(error: TaxonomyError) -> Self {
        Self::BadDescriptor(error.to_string())
    }
}

impl From<RegistryError> for AdapterError {
    fn from(error: RegistryError) -> Self {
        Self::Registry(error.to_string())
    }
}

/// One workspace + its index as a federated knowledge source. Owns
/// its embedder and lemma holder per binding (same construction the
/// MCP shell does per request today, one home now): recall through
/// this node shares one backend per binding instead of one per plan.
pub struct GuidanceNode {
    node: NodeId,
    descriptor: SourceDescriptor,
    db: Arc<GuidanceSearchDb>,
    workspace: Option<PathBuf>,
    embedder: Option<Box<dyn fluent_llm::embeddings::EmbeddingProvider>>,
    nlp: LazyNlp,
}

impl std::fmt::Debug for GuidanceNode {
    /// Identity only: the embedder and pipeline are deliberately
    /// opaque (same rule as the registry's handle map).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GuidanceNode")
            .field("node", &self.node.0)
            .field("workspace", &self.workspace)
            .field("has_embedder", &self.has_embedder())
            .finish()
    }
}

impl GuidanceNode {
    /// Bind one workspace + DB as a named node. The descriptor root
    /// is the workspace path (or the node name when no workspace is
    /// configured — an opaque scope label, never a filesystem path:
    /// the confinement filter only engages on a configured workspace).
    pub fn bound(
        db: Arc<GuidanceSearchDb>,
        workspace: Option<PathBuf>,
        node_name: &str,
    ) -> Result<Self, AdapterError> {
        // Fallible identity first: operator-supplied names map to the
        // typed refusal, never a panic and never a silent default.
        let node = NodeId::try_new(node_name).map_err(|_| AdapterError::EmptyNode)?;
        let root = workspace
            .as_deref()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_else(|| node_name.to_string());
        // One workspace, one language family today: the extractor
        // already parses C/C++ beside Rust, but node language
        // registration waits for the second node that proves it.
        let descriptor = SourceDescriptor::new(node.clone(), &root, vec!["code".to_string()])?
            .with_languages(vec!["rust".to_string()]);
        let embedder = workspace.as_deref().and_then(|workspace| {
            let cfg = guidance_core::config::load_config(workspace).unwrap_or_default();
            crate::embed::embedder_from_config(&cfg)
        });
        Ok(Self::assembled(node, descriptor, db, workspace, embedder))
    }

    /// Bind a DB with no workspace: infallible (the name is fixed,
    /// the root is the name, there is no backend to load). Serves
    /// unfiltered — the shell labels it freshness-Unknown — exactly
    /// as the unconfigured shell serves today.
    #[must_use]
    pub fn unscoped(db: Arc<GuidanceSearchDb>, node_name: &str) -> Self {
        debug_assert!(!node_name.trim().is_empty());
        let node = NodeId::new(node_name);
        let descriptor = SourceDescriptor::new(node.clone(), node_name, vec!["code".to_string()])
            .map(|descriptor| descriptor.with_languages(vec!["rust".to_string()]))
            .expect("fixed name and kinds cannot fail descriptor validation");
        Self::assembled(node, descriptor, db, None, None)
    }

    /// Shared assembly: validation lives in the constructors above,
    /// never here.
    fn assembled(
        node: NodeId,
        descriptor: SourceDescriptor,
        db: Arc<GuidanceSearchDb>,
        workspace: Option<PathBuf>,
        embedder: Option<Box<dyn fluent_llm::embeddings::EmbeddingProvider>>,
    ) -> Self {
        Self {
            node,
            descriptor,
            db,
            workspace,
            embedder,
            nlp: LazyNlp::new(),
        }
    }

    /// Whether a vector backend is configured (the explicit
    /// `vector:true` decline reads this, never a silent fallback).
    #[must_use]
    pub fn has_embedder(&self) -> bool {
        self.embedder.is_some()
    }

    /// Register this node, refusing cross-node root overlap: two node
    /// ids answering for one root would leak paths across nodes, so
    /// the second registration fails closed. Root comparison reuses
    /// the sync guard's absolutization, never a second normalization.
    pub fn register(registry: &SourceRegistry, node: Arc<Self>) -> Result<(), AdapterError> {
        if let Some(workspace) = node.workspace.as_deref() {
            let root = absolute_or(workspace.to_path_buf());
            if root.is_relative() {
                return Err(AdapterError::NonAbsoluteRoot(
                    workspace.to_string_lossy().into_owned(),
                ));
            }
            for other in registry.sources() {
                // Unscoped nodes label their root with a bare name, not
                // a path: relative roots never collide (comparing them
                // would join different CWDs and invent overlap).
                if PathBuf::from(&other.describe().root).is_relative() {
                    continue;
                }
                let other_root = absolute_or(PathBuf::from(&other.describe().root));
                if other.node_id() != &node.node && other_root == root {
                    return Err(AdapterError::DuplicateRoot(
                        root.to_string_lossy().into_owned(),
                    ));
                }
            }
        }
        registry.register(node)?;
        Ok(())
    }

    /// Run one recall plan through the shared core with the shared
    /// policy mapping, then drop what cannot be confined. Empty recall
    /// is the typed `is_empty` signal (callers map it to abstention,
    /// never to tool errors); every other failure travels typed for
    /// the shell to render.
    pub fn recall_plan(
        &self,
        plan: &SearchPlan,
        mode: SearchMode,
    ) -> Result<Vec<SearchHit>, RecallError> {
        let storage = GuidanceDbStorage::new(&self.db);
        let policy = RecallPolicy::for_surface(plan, mode);
        run_recall_with_policy(
            plan,
            &storage,
            self.embedder.as_deref(),
            self.nlp.get(),
            policy,
        )
        .map(|output| self.confine_hits(output.hits))
    }

    /// Run every query plan and merge best-wins per entity id, rank
    /// order. Moved (not copied) from the MCP shell: this is the one
    /// multi-query recall home.
    pub fn recall_merged(
        &self,
        plans: &[SearchPlan],
        mode: SearchMode,
    ) -> Result<Vec<SearchHit>, RecallError> {
        let mut merged: Vec<SearchHit> = Vec::new();
        for plan in plans {
            match self.recall_plan(plan, mode) {
                Ok(hits) => {
                    for hit in hits {
                        if let Some(existing) = merged
                            .iter_mut()
                            .find(|known| known.entity.id == hit.entity.id)
                        {
                            if hit.score > existing.score {
                                *existing = hit;
                            }
                        } else {
                            merged.push(hit);
                        }
                    }
                }
                Err(error) => {
                    // Empty recall is an empty result, never a tool
                    // error — unless every query failed loudly. The
                    // signal is the typed predicate, never prose.
                    if !error.is_empty() {
                        return Err(error);
                    }
                }
            }
        }
        merged.sort_by(|left, right| {
            right
                .score
                .partial_cmp(&left.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        Ok(merged)
    }

    /// Fused recall for one query: the planner owns intent, the fused
    /// policy owns the routes. Mirrors the shell's fused plan arm
    /// exactly (no filters — the federation query language is one
    /// query string plus a limit; scoped filtering rides `Scope`).
    pub fn recall_fused(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>, RecallError> {
        let planned = QueryPlanner::plan(query, false);
        let plan = plan_from_query(query, &planned, limit);
        self.recall_plan(&plan, SearchMode::Fuse)
    }

    /// Resolution vocabulary for these hits: kind + scope shape from
    /// metadata with callee keys loaded from the persisted graph rows
    /// for the hit files. One canonicalization home with the core
    /// builder (`with_raw_calls`); unrecorded symbols make no call
    /// claim (empty, never a veto), exactly as the core treats
    /// missing harvest rows.
    #[must_use]
    pub fn contrast_vocab(&self, hits: &[SearchHit]) -> Vec<ResolvableSymbol> {
        use std::collections::HashMap;
        let mut calls_by_file_name: HashMap<(String, String), Vec<String>> = HashMap::new();
        for row in self.db.graph_symbol_rows().unwrap_or_default() {
            calls_by_file_name
                .entry((row.file.clone(), row.name.clone()))
                .or_default()
                .extend(row.calls.iter().cloned());
        }
        let names_symbol = |metadata: &Option<EntityMetadata>, name: &str| {
            matches!(
                metadata,
                Some(EntityMetadata::Code {
                    symbol_name: Some(candidate),
                    ..
                }) if candidate == name
            )
        };
        // Symbol set first (dedupe + order live in the listing): one
        // entry per (name, kind, scope), calls unioned across the hit
        // files that name the symbol — the serving mirror of the
        // core's same-keyed union.
        contrast_symbols_of(hits)
            .into_iter()
            .map(|(name, kind, scope)| {
                let mut raw: Vec<String> = Vec::new();
                for hit in hits {
                    let carries = names_symbol(&hit.entity.metadata, &name)
                        || hit
                            .evidence
                            .iter()
                            .any(|evidence| names_symbol(&evidence.metadata, &name));
                    if !carries {
                        continue;
                    }
                    if let Some(stored) = calls_by_file_name.get(&(
                        hit.file.absolute_path.clone(),
                        name.clone(),
                    )) {
                        raw.extend(stored.iter().cloned());
                    }
                }
                ResolvableSymbol::with_raw_calls(&name, kind, !scope.is_empty(), &raw)
            })
            .collect()
    }

    /// Fragment/embedding/HNSW counters for the status tool. Moved
    /// (not copied) from the MCP shell: one counts home.
    #[must_use]
    pub fn status_counts(&self) -> serde_json::Value {
        serde_json::json!({
            "node_count": self.db.fragment_count().unwrap_or(0),
            "embedding_count": self.db.embedded_fragment_count().unwrap_or(0),
            "hnsw_active": self.db.has_hnsw(),
            "hnsw_points": self.db.hnsw_len(),
        })
    }

    /// Drop hits the workspace cannot confine: an absolute path
    /// outside the root is never served, however the row got into the
    /// index (copied/stale DBs are the sync startup guard's business;
    /// serving filters on the same absolutization it uses, plus the
    /// shared lexical clean so `..` segments cannot fake a prefix).
    /// Without a configured workspace there is no root to check
    /// against, so hits pass through exactly as the shell serves them
    /// today.
    fn confine_hits(&self, hits: Vec<SearchHit>) -> Vec<SearchHit> {
        let Some(workspace) = self.workspace.as_deref() else {
            return hits;
        };
        // One cleaned root for every comparison: an un-cleanable
        // root refuses the whole set instead of comparing clean hits
        // against a raw prefix.
        let Some(clean_root) =
            common_core::path::normalize_std_path(&absolute_or(workspace.to_path_buf()))
        else {
            return Vec::new();
        };
        hits.into_iter()
            .filter(|hit| {
                let absolute = absolute_or(PathBuf::from(&hit.file.absolute_path));
                // Fail-closed clean: `..` above the root normalizes to
                // `None` (never served); anything else compares clean.
                let Some(clean) = common_core::path::normalize_std_path(&absolute) else {
                    return false;
                };
                // Directories never serve: a path swapped for a
                // directory between index and serve stays unserved.
                clean.starts_with(&clean_root) && !clean.is_dir()
            })
            .collect()
    }
}

/// Stable node name for a workspace: the directory file name, or
/// the unscoped fallback when no workspace is configured. Never
/// empty (the empty name is refused at binding time).
#[must_use]
pub fn node_name_for(workspace: &Option<PathBuf>) -> String {
    workspace
        .as_deref()
        .and_then(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "guidance".to_string())
}

/// Tool-execution fault: a code for the envelope plus a message for
/// the operator. Rendered by the shell, never by the registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolFault {
    /// JSON-RPC error code.
    pub code: i32,
    /// Human message (never a citation, never a finding).
    pub message: String,
}

/// Select and run one registered WASM tool for the query. Moved (not
/// copied) from the MCP shell: pinned names skip recall (unknown
/// names are rejected); unsettled selection falls back to recall
/// order; empty recall and execution failures are faults so callers
/// never mistake silence for success.
pub fn execute_tool(
    dispatcher: Option<&wasm_llm_tools::execution::SelectToolUnit>,
    query: &str,
    tool: Option<&str>,
) -> Result<wasm_llm_tools::execution::SelectedToolOutput, ToolFault> {
    use fluent_wvr::WorkContext;
    let fault = |code: i32, message: String| ToolFault { code, message };
    let dispatcher =
        dispatcher.ok_or_else(|| fault(-32000, "tool dispatch not configured".to_string()))?;
    let mut ctx = WorkContext::default();
    ctx.metadata
        .insert("query".into(), query.to_string().into());
    let outcome = match tool {
        Some(name) => match dispatcher.descriptor(name) {
            Some(descriptor) => dispatcher.execute_pinned(&ctx, &[descriptor]),
            None => return Err(fault(-32602, format!("unknown tool: {name}"))),
        },
        // Unpinned dispatch runs the unit's work entry point (recall →
        // calibrated selection), never a guess.
        None => WvrWorkUnit::execute(dispatcher, &ctx),
    };
    let output = outcome.map_err(|error| fault(-32000, error.to_string()))?;
    output
        .data_take()
        .map_err(|error| fault(-32000, error.to_string()))
}

impl KnowledgeSource for GuidanceNode {
    fn node_id(&self) -> &NodeId {
        &self.node
    }

    fn describe(&self) -> &SourceDescriptor {
        &self.descriptor
    }

    fn search(&self, query: &str, limit: usize) -> Result<Vec<RankedHit>, SourceError> {
        // Blank queries abstain without touching the index (the shell
        // rejects them earlier; the federation path must not invent
        // work for them either).
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }
        match self.recall_fused(query, limit) {
            Ok(hits) => Ok(hits
                .into_iter()
                .enumerate()
                .map(|(position, hit)| {
                    RankedHit::new(
                        &self.node,
                        &hit.entity.id,
                        &hit.file.relative_path,
                        position + 1,
                        hit.score.value(),
                    )
                })
                .collect()),
            // The typed empty-recall signal is an abstention (an
            // emptied source contributes a marked abstention
            // downstream, never an error); anything else is a backend
            // failure the merge must see as such.
            Err(error) if error.is_empty() => Ok(Vec::new()),
            Err(error) => Err(SourceError::Unavailable(error.to_string())),
        }
    }
}

#[cfg(test)]
#[path = "../tests/adapter_parity.rs"]
mod parity_tests;

#[cfg(test)]
#[path = "../tests/adapter_confinement.rs"]
mod confinement_tests;

#[cfg(test)]
#[path = "../tests/adapter_federation.rs"]
mod federation_tests;

#[cfg(test)]
#[path = "../tests/adapter_contrast.rs"]
mod contrast_tests;

#[cfg(test)]
#[path = "../tests/adapter_serving_pins.rs"]
mod serving_pins_tests;

// Contrast helpers live in one module under one documented allow:
// battery-served today, wired by the MCP/CLI contrast tool next —
// never a silent second renderer and never scattered allows.
#[allow(dead_code)]
#[path = "adapter_contrast.rs"]
mod adapter_contrast;
#[cfg(test)]
pub use adapter_contrast::explain_contrast;

use self::adapter_contrast::contrast_symbols_of;
