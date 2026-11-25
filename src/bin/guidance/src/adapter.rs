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
use guidance_core::query::recall::{run_recall_with_policy, RecallPolicy, SearchMode};
use guidance_core::query::resolve::{resolve_counterpart, ResolvableSymbol};
use guidance_core::query::search_db::GuidanceSearchDb;
use guidance_core::search_types::{
    CodeSymbolType, EntityMetadata, FragmentContent, SearchHit, SearchPlan,
};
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
        if node_name.trim().is_empty() {
            return Err(AdapterError::EmptyNode);
        }
        let root = workspace
            .as_deref()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_else(|| node_name.to_string());
        let node = NodeId::new(node_name);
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

    /// Override the descriptor languages (default `rust`): the C++
    /// node registers `cpp` so agents always tell sources apart.
    /// Builder-style; validation already happened at `bound`.
    /// Test-only today (the second production node arrives with the
    /// cross-language serving path); kept, not deleted, because the
    /// descriptor must name the language before agents compare
    /// sources.
    #[allow(dead_code)]
    #[must_use]
    pub fn with_languages(mut self, languages: Vec<String>) -> Self {
        self.descriptor = self.descriptor.clone().with_languages(languages);
        self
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
    /// policy mapping, then drop what cannot be confined. The `"No
    /// results"` / `"no rows"` errors are the core's empty-recall
    /// signal (callers map them to abstention, never to tool errors);
    /// every other failure is a named string for the shell to render.
    pub fn recall_plan(
        &self,
        plan: &SearchPlan,
        mode: SearchMode,
    ) -> Result<Vec<SearchHit>, String> {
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
        .map_err(|error| error.to_string())
    }

    /// Run every query plan and merge best-wins per entity id, rank
    /// order. Moved (not copied) from the MCP shell: this is the one
    /// multi-query recall home.
    pub fn recall_merged(
        &self,
        plans: &[SearchPlan],
        mode: SearchMode,
    ) -> Result<Vec<SearchHit>, String> {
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
                    // An empty recall (e.g. no FTS rows) is an empty
                    // result, never a tool error — unless every query
                    // failed loudly.
                    if !error.contains("No results") && !error.contains("no rows") {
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
    pub fn recall_fused(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>, String> {
        let planned = QueryPlanner::plan(query, false);
        let mut plan = plan_from_query(query, planned.intent, limit);
        plan.prefer_symbol = Some(planned.prefer_symbol);
        self.recall_plan(&plan, SearchMode::Fuse)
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
        let root = absolute_or(workspace.to_path_buf());
        hits.into_iter()
            .filter(|hit| {
                let absolute = absolute_or(PathBuf::from(&hit.file.absolute_path));
                // Fail-closed clean: `..` above the root normalizes to
                // `None` (never served); anything else compares clean.
                let Some(clean) = common_core::path::normalize_std_path(&absolute) else {
                    return false;
                };
                !clean.is_dir() && clean.starts_with(&root)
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
            // The core's empty-recall signal is an abstention (an
            // emptied source contributes a marked abstention
            // downstream, never an error); anything else is a backend
            // failure the merge must see as such.
            Err(error) if error.contains("No results") || error.contains("no rows") => {
                Ok(Vec::new())
            }
            Err(error) => Err(SourceError::Unavailable(error)),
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

// ── Cross-language contrast (parallel explain) ──
//
// Battery-served today: the bilingual battery (`adapter_contrast.rs`)
// is the consumer. The MCP/CLI contrast tool wires `explain_contrast`
// next; until then each entry carries a test-only allowance (same
// shape as `with_languages` above), never a silent second renderer.

/// Every distinct `(name, kind, scope)` code symbol named by these
/// hits, in first-seen order. Entity metadata and evidence metadata
/// both speak; a symbol named twice is listed once.
#[allow(dead_code)]
#[must_use]
pub fn contrast_symbols_of(hits: &[SearchHit]) -> Vec<(String, CodeSymbolType, String)> {
    let mut out: Vec<(String, CodeSymbolType, String)> = Vec::new();
    let mut push_metadata = |metadata: &Option<EntityMetadata>| {
        if let Some(EntityMetadata::Code {
            symbol_name: Some(name),
            scope,
            symbol_type,
            ..
        }) = metadata
        {
            let scope = scope.clone().unwrap_or_default();
            if !out.iter().any(|(known_name, known_kind, known_scope)| {
                known_name == name && known_kind == symbol_type && known_scope == &scope
            }) {
                out.push((name.clone(), *symbol_type, scope));
            }
        }
    };
    for hit in hits {
        push_metadata(&hit.entity.metadata);
        for evidence in &hit.evidence {
            push_metadata(&evidence.metadata);
        }
    }
    out
}

/// The same symbols as resolution vocabulary: kind + scope shape
/// from metadata, no callee claims (hits carry no call sets — the
/// resolver treats empty as abstain, never veto).
fn contrast_vocab_of(hits: &[SearchHit]) -> Vec<ResolvableSymbol> {
    contrast_symbols_of(hits)
        .into_iter()
        .map(|(name, kind, scope)| ResolvableSymbol {
            name,
            kind,
            scoped: !scope.is_empty(),
            calls: std::collections::BTreeSet::new(),
        })
        .collect()
}

/// Display title for one hit. Same rule as the MCP shell's title
/// (first declared code name in evidence, else the entity id): one
/// title rule, two renderers.
#[allow(dead_code)]
fn contrast_label(hit: &SearchHit) -> String {
    for evidence in &hit.evidence {
        if let Some(EntityMetadata::Code {
            symbol_name: Some(name),
            ..
        }) = &evidence.metadata
        {
            return name.clone();
        }
    }
    hit.entity.id.clone()
}

/// First text payload of one hit: the first non-empty evidence text,
/// else the entity text, else the label. Tiers stay single-full —
/// the shared LOD rule picks the fallback, never a second copy.
#[allow(dead_code)]
fn contrast_body(hit: &SearchHit) -> String {
    for evidence in &hit.evidence {
        if let FragmentContent::Text { text } = &evidence.content {
            if !text.trim().is_empty() {
                return text.clone();
            }
        }
    }
    if let FragmentContent::Text { text } = &hit.entity.content {
        if !text.trim().is_empty() {
            return text.clone();
        }
    }
    contrast_label(hit)
}

/// One contrast row per hit (up to `limit`), provenance-tagged at
/// the serving node so agents always tell sources apart.
#[allow(dead_code)]
#[must_use]
pub fn contrast_rows_for(
    hits: &[SearchHit],
    node: &NodeId,
    limit: usize,
) -> Vec<fluent_knowledge::contrast::ContrastRow> {
    hits
        .iter()
        .take(limit)
        .map(|hit| {
            fluent_knowledge::contrast::ContrastRow::new(
                &contrast_label(hit),
                &contrast_body(hit),
                &format!("[{}] {}", node.0, hit.file.relative_path),
            )
        })
        .collect()
}

/// Parallel explain on two nodes: recall each side independently,
/// pair established counterparts through canonical keys, render both
/// sides juxtaposed with provenance. An empty side renders an
/// explicit abstention marker, never silence; the mapping block lists
/// only established key equalities, never comparison prose.
#[allow(dead_code)]
pub fn explain_contrast(
    query: &str,
    left: &GuidanceNode,
    right: &GuidanceNode,
    limit: usize,
) -> Result<String, String> {
    let recall = |node: &GuidanceNode| match node.recall_fused(query, limit) {
        Ok(hits) => Ok(hits),
        Err(error) if error.contains("No results") || error.contains("no rows") => {
            Ok(Vec::new())
        }
        Err(error) => Err(error),
    };
    let left_hits = recall(left)?;
    let right_hits = recall(right)?;
    let left_rows = contrast_rows_for(&left_hits, left.node_id(), limit);
    let right_rows = contrast_rows_for(&right_hits, right.node_id(), limit);
    // Pairing composes the one resolver: each distinct left symbol
    // resolved against the right vocabulary (fuzzy arm authorized —
    // the battery gates it), first spelling wins per key, output
    // sorted by key so repeats are byte-identical.
    let right_vocab = contrast_vocab_of(&right_hits);
    let mut mappings: Vec<(String, String, String)> = Vec::new();
    for (name, kind, scope) in contrast_symbols_of(&left_hits) {
        let query_symbol = ResolvableSymbol {
            name: name.clone(),
            kind,
            scoped: !scope.is_empty(),
            calls: std::collections::BTreeSet::new(),
        };
        if let Some(hit) = resolve_counterpart(&query_symbol, &right_vocab, true) {
            let display = if scope.is_empty() {
                name
            } else {
                format!("{scope}::{name}")
            };
            if !mappings.iter().any(|(key, _, _)| key == &hit.key) {
                mappings.push((hit.key, display, hit.name));
            }
        }
    }
    mappings.sort();
    let mut out = String::new();
    if mappings.is_empty() {
        out.push_str("## Mappings: none established — juxtaposition only.\n");
    } else {
        out.push_str("## Mappings (canonical → left ↔ right)\n");
        for (key, left_display, right_name) in &mappings {
            out.push_str(&format!("- `{key}`: {left_display} ↔ {right_name}\n"));
        }
    }
    out.push_str(&fluent_knowledge::contrast::render_contrast(
        query,
        &left.node_id().0,
        &left_rows,
        &right.node_id().0,
        &right_rows,
        0,
    ));
    Ok(out)
}
