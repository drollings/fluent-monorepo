//! P3 dependency graph (L4): file-layer `DependencyGraph` over import
//! edges (harvested by the P2 adapters — never a second parser) plus
//! symbol-level call edges, with deterministic graph re-rank and
//! role-coverage tiebreak over fused candidates.

use crate::ast_parser::AstParser;
use crate::extractor::code::harvest_file_entities;
use crate::extractor::ExtractSource;
use crate::query::fusion::RecallCandidate;
use crate::query::tokens::{lower_dedup_push, split_tokens};
use crate::search_types::{EntityMetadata, FileKind};
use fluent_dag::dep_graph::{DependencyGraph, GraphError};
use spacy_rs::routing::RoutingSignal;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use thiserror::Error;

/// Graph build failure.
#[derive(Debug, Error)]
pub enum GraphIndexError {
    /// Dependency graph bookkeeping failed.
    #[error("graph error: {0}")]
    Graph(String),
    /// Harvest failed (parse errors are per-file data, never fatal here).
    #[error("harvest error: {0}")]
    Harvest(String),
}

impl From<GraphError> for GraphIndexError {
    fn from(error: GraphError) -> Self {
        Self::Graph(error.to_string())
    }
}

/// One file's harvest inputs (bytes owned by the caller).
#[derive(Debug, Clone)]
pub struct HarvestInput {
    /// Normalized absolute path.
    pub path: String,
    /// Extractor format (`rust`, `typescript`, …).
    pub format: String,
    /// Full file text.
    pub text: String,
}

/// A resolved symbol definition site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolDef {
    /// Defining file (normalized absolute path).
    pub file: String,
    /// Declared symbol name.
    pub symbol: String,
}

/// Resolution tier of a graph edge: which machinery produced it.
/// Every edge carries its tier, so an answer never overstates how a
/// relation was established. Only the syntactic tier exists today;
/// resolved edges (exact references) land as a second producer later.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum EdgeTier {
    /// Name-based edges, always available and error-tolerant.
    Syntactic,
    /// Exact references (reserved for a resolved producer).
    Resolved,
}

impl EdgeTier {
    /// Stable tier name for answers and reports.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Syntactic => "syntactic",
            Self::Resolved => "resolved",
        }
    }

    /// Additive retrieval label: both edge kinds come from deterministic
    /// exact machinery (parsing, name resolution), differing only in
    /// precision, which `as_str` already records. Pure naming.
    #[must_use]
    pub fn retrieval_tier(self) -> crate::search_types::RetrievalTier {
        crate::search_types::RetrievalTier::Exact
    }
}

/// A caller → callee-name edge (callee resolved at build).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallEdge {
    /// Calling file.
    pub caller_file: String,
    /// Calling symbol, if named.
    pub caller_symbol: Option<String>,
    /// Raw callee name.
    pub callee: String,
    /// Files defining the callee (empty when unresolved).
    pub callee_files: Vec<String>,
    /// How the callee name resolved to definition sites.
    pub resolution: ResolutionMethod,
    /// Which machinery produced the edge.
    pub tier: EdgeTier,
}

/// How a bare name resolved to definition sites. Producer-confidence
/// only (how sure the indexer is about identity) — never a correctness
/// verdict, and never alone a reason to delete or rewrite. Delete-adjacent
/// consumers expand on `Homonym`/`Unresolved`, never narrow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ResolutionMethod {
    /// Exactly one definition site in the workspace.
    Unique,
    /// `count` sites share the name; every candidate stays reachable.
    Homonym { count: usize },
    /// No definition site found; the edge contributes no file.
    Unresolved,
}

impl ResolutionMethod {
    /// Certain enough to act on directly. Anything else expands.
    #[must_use]
    pub fn is_unique(&self) -> bool {
        matches!(self, Self::Unique)
    }

    /// Suffix for rendered context lines; `None` when certain, so
    /// certain lines render byte-identically to before.
    #[must_use]
    pub fn render_note(&self) -> Option<String> {
        match self {
            Self::Unique => None,
            Self::Homonym { count } => Some(format!("ambiguous: {count} candidates")),
            Self::Unresolved => Some("unresolved".to_string()),
        }
    }
}

/// An importer → specifier edge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportEdge {
    /// Importing file.
    pub importer: String,
    /// Raw specifier text.
    pub specifier: String,
    /// Resolved target file, if any.
    pub resolved_file: Option<String>,
    /// Which machinery produced the edge.
    pub tier: EdgeTier,
}

/// Owning package for one harvested definition file: the workspace
/// prefix strips (absolute harvest paths) or passes through
/// (already-relative), then the shared component table attributes the
/// narrowest gate. Empty (unknown) packages read as absent — one home
/// for def→crate attribution, composing the same table the doc side
/// resolves through. Pure.
#[must_use]
pub fn crate_package_for_def_file(workspace: &std::path::Path, file: &str) -> Option<String> {
    let rel = std::path::Path::new(file)
        .strip_prefix(workspace)
        .map_or_else(
            |_| file.to_string(),
            |rel| rel.to_string_lossy().into_owned(),
        );
    let gate = crate::component_map::component_gate_for_path(&rel);
    (!gate.package.is_empty()).then_some(gate.package)
}

/// Anchor-file cap for query-time closure expansion: the top-N fused
/// files seed the depth-1 expansion (mirrors the L4 re-rank's top-3
/// anchors — one anchor convention, two consumers). Bounds the flood
/// axis before the expansion runs.
pub const CLOSURE_ANCHOR_FILES: usize = 3;

/// Direction of a context edge toward its anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ContextDirection {
    /// The file depends on the anchor (importer/caller of the anchor).
    Dependent,
    /// The anchor depends on the file (import/call target of the anchor).
    Dependency,
}

/// Family of the edge carrying a context relation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ContextFamily {
    /// Import/specifier edge.
    Import,
    /// Call edge.
    Call,
}

/// One depth-1 context edge: an anchor's graph neighbor with provenance
/// (which anchor, which direction, which edge). Ordered for
/// deterministic rendering.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ContextEdge {
    /// Neighbor file.
    pub file: String,
    /// Anchor file.
    pub anchor: String,
    /// Direction toward the anchor.
    pub direction: ContextDirection,
    /// Edge family.
    pub family: ContextFamily,
    /// Raw edge detail (specifier text or callee name).
    pub via: String,
    /// How the edge target resolved (imports that reach this struct
    /// are resolved by construction, so always `Unique`).
    pub resolution: ResolutionMethod,
    /// Which machinery produced the edge.
    pub tier: EdgeTier,
}

/// Query-side graph signals: routing-signal lemmas (predicate + roles),
/// lowercased. Built from `extract_routing_signals` — no new NLP.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GraphQuerySignals {
    /// Predicate lemmas.
    pub predicate: Vec<String>,
    /// Role lemmas (subject, objects, modifiers, qualifiers).
    pub roles: Vec<String>,
}

/// Build query signals from routing signals (predicate + role lemmas).
#[must_use]
pub fn signals_from_routing(signals: &[RoutingSignal]) -> GraphQuerySignals {
    let mut predicate = Vec::new();
    let mut roles = Vec::new();
    for signal in signals {
        lower_dedup_push(&mut predicate, &signal.predicate);
        if let Some(subject) = &signal.subject {
            lower_dedup_push(&mut roles, subject);
        }
        if let Some(object) = &signal.direct_object {
            lower_dedup_push(&mut roles, object);
        }
        if let Some(object) = &signal.indirect_object {
            lower_dedup_push(&mut roles, object);
        }
        for modifier in &signal.modifiers {
            lower_dedup_push(&mut roles, modifier);
        }
        for qualifier in &signal.qualifiers {
            lower_dedup_push(&mut roles, qualifier);
        }
    }
    GraphQuerySignals { predicate, roles }
}

/// L4 boost weights (additive over fused RRF scores; deterministic).
/// Canonical home is [`crate::query::rrf`] — re-exported here with
/// identical values so the L4 contract surface stays stable.
pub use crate::query::rrf::{
    CALL_BOOST as L4_CALL_BOOST, DEPENDENT_BOOST as L4_DEPENDENT_BOOST,
    ROLE_EPSILON as L4_ROLE_EPSILON, SAME_FILE_BOOST as L4_SAME_FILE_BOOST,
    SCOPE_BOOST as L4_SCOPE_BOOST,
};

/// Dependency graph over indexed files + symbol call edges (L4 re-rank).
pub struct GraphIndex {
    files: DependencyGraph<String>,
    symbol_defs: HashMap<String, Vec<SymbolDef>>,
    call_edges: Vec<CallEdge>,
    import_edges: Vec<ImportEdge>,
}

impl GraphIndex {
    /// Build from harvested file inputs (pure; the DB-backed constructor
    /// feeds the same path).
    pub fn build(files: &[HarvestInput], roots: &[String]) -> Result<Self, GraphIndexError> {
        let mut parser = AstParser::new();
        let mut per_file: Vec<(String, crate::extractor::code::HarvestedFile)> = Vec::new();
        for file in files {
            let harvested = harvest_file_entities(
                &mut parser,
                &ExtractSource {
                    file_id: file.path.clone(),
                    text: file.text.clone(),
                    format: file.format.clone(),
                    kind: FileKind::Code,
                },
            )
            .map_err(|e| GraphIndexError::Harvest(e.to_string()))?;
            per_file.push((file.path.clone(), harvested));
        }
        Self::assemble(&per_file, roots)
    }

    /// Build from persisted rows (no file reads, no parsing): every known
    /// file contributes an entry — even with no edges or symbols, so
    /// specifier resolution probes the full workspace — then the shared
    /// `assemble` registration loop runs over the reconstituted inputs.
    /// Rows for unknown files are ignored (stale by definition).
    /// Scopes are not persisted (no consumer reads them); calls ride
    /// along so call edges reconstitute exactly.
    pub fn build_from_rows(
        known_files: &[String],
        edges: &[(String, String)],
        symbols: &[(String, String, Vec<String>)],
        roots: &[String],
    ) -> Result<Self, GraphIndexError> {
        use crate::extractor::code::{HarvestedFile, HarvestedSymbol};
        let known: HashSet<&String> = known_files.iter().collect();
        let mut per_file: HashMap<String, HarvestedFile> = HashMap::new();
        for path in known_files {
            per_file.entry(path.clone()).or_default();
        }
        for (importer, specifier) in edges {
            if known.contains(importer) {
                per_file
                    .entry(importer.clone())
                    .or_default()
                    .imports
                    .push(specifier.clone());
            }
        }
        for (name, file, calls) in symbols {
            if known.contains(file) {
                per_file
                    .entry(file.clone())
                    .or_default()
                    .symbols
                    .push(HarvestedSymbol {
                        name: if name.is_empty() {
                            None
                        } else {
                            Some(name.clone())
                        },
                        scope: Vec::new(),
                        calls: calls.clone(),
                    });
            }
        }
        let ordered: Vec<(String, HarvestedFile)> = per_file.into_iter().collect();
        let ordered = common_core::sort::sorted_by_vec(ordered, |a, b| a.0.cmp(&b.0));
        Self::assemble(&ordered, roots)
    }

    /// Hydrate from a committed index (no file reads, no parsing):
    /// the shared row-to-graph assembly behind the binary's sync and
    /// the read plane's graph queries. One implementation, two callers.
    pub fn hydrate_from_db(
        db: &crate::query::search_db::GuidanceSearchDb,
        roots: &[String],
    ) -> Result<Self, GraphIndexError> {
        use search_vector::VectorDbError;
        let files = db.list_files().map_err(|error| match error {
            VectorDbError::Serialization(detail) => GraphIndexError::Harvest(detail),
            other => GraphIndexError::Harvest(other.to_string()),
        })?;
        let known: Vec<String> = files.into_iter().map(|file| file.absolute_path).collect();
        let edges: Vec<(String, String)> = db
            .graph_edge_rows()
            .map_err(|error| GraphIndexError::Harvest(error.to_string()))?
            .into_iter()
            .map(|row| (row.importer, row.specifier))
            .collect();
        let symbols: Vec<(String, String, Vec<String>)> = db
            .graph_symbol_rows()
            .map_err(|error| GraphIndexError::Harvest(error.to_string()))?
            .into_iter()
            .map(|row| (row.name, row.file, row.calls))
            .collect();
        Self::build_from_rows(&known, &edges, &symbols, roots)
    }

    /// Guarded build from rows: refuse before assembling when the
    /// caller-computed expected generation differs from the committed
    /// one. `build_from_rows` keeps its shape for existing callers.
    pub fn build_guarded(
        known_files: &[String],
        edges: &[(String, String)],
        symbols: &[(String, String, Vec<String>)],
        roots: &[String],
        expected_generation: &str,
        committed_generation: Option<&str>,
    ) -> Result<Self, GraphIndexError> {
        if committed_generation != Some(expected_generation) {
            return Err(GraphIndexError::Harvest(format!(
                "index generation mismatch: expected {expected_generation}"
            )));
        }
        Self::build_from_rows(known_files, edges, symbols, roots)
    }

    fn assemble(
        per_file: &[(String, crate::extractor::code::HarvestedFile)],
        roots: &[String],
    ) -> Result<Self, GraphIndexError> {
        let mut symbol_defs: HashMap<String, Vec<SymbolDef>> = HashMap::new();
        for (path, harvested) in per_file {
            for symbol in &harvested.symbols {
                if let Some(name) = &symbol.name {
                    symbol_defs
                        .entry(name.clone())
                        .or_default()
                        .push(SymbolDef {
                            file: path.clone(),
                            symbol: name.clone(),
                        });
                }
            }
        }
        let mut import_edges = Vec::new();
        let mut file_deps: HashMap<String, HashSet<String>> = HashMap::new();
        // One lexical index, not one set per import edge: the old call
        // rebuilt and hashed the full path set inside the loop.
        let known = KnownIndex::build(per_file.iter().map(|(path, _)| path.clone()));
        for (path, harvested) in per_file {
            file_deps.entry(path.clone()).or_default();
            for specifier in &harvested.imports {
                let resolved = resolve_import(path, specifier, roots, &known)
                    // A file never depends on itself at file
                    // granularity: self-hits read as unresolved.
                    .filter(|target| target != path);
                if let Some(target) = &resolved {
                    file_deps
                        .entry(path.clone())
                        .or_default()
                        .insert(target.clone());
                }
                let tier = if resolved.is_some() {
                    EdgeTier::Resolved
                } else {
                    EdgeTier::Syntactic
                };
                import_edges.push(ImportEdge {
                    importer: path.clone(),
                    specifier: specifier.clone(),
                    resolved_file: resolved,
                    tier,
                });
            }
        }
        let mut call_edges = Vec::new();
        for (path, harvested) in per_file {
            for symbol in &harvested.symbols {
                for callee in &symbol.calls {
                    let defs = symbol_defs.get(callee);
                    // Every definition file counts for call resolution:
                    // a caller usually lives beside its callee, and
                    // dropping same-file definitions blinds `callers`
                    // to the common case. File-dependency edges stay
                    // cross-file so the dep graph never self-loops.
                    let callee_files: Vec<String> = defs
                        .map(|defs| defs.iter().map(|def| def.file.clone()).collect())
                        .unwrap_or_default();
                    // Count sites, not surviving files: a self-only name
                    // is certain (one site) even with no file edge.
                    let resolution = match defs.map_or(0, Vec::len) {
                        0 => ResolutionMethod::Unresolved,
                        1 => ResolutionMethod::Unique,
                        count => ResolutionMethod::Homonym { count },
                    };
                    for target in &callee_files {
                        if target != path {
                            file_deps
                                .entry(path.clone())
                                .or_default()
                                .insert(target.clone());
                        }
                    }
                    call_edges.push(CallEdge {
                        caller_file: path.clone(),
                        caller_symbol: symbol.name.clone(),
                        callee: callee.clone(),
                        callee_files,
                        resolution,
                        tier: EdgeTier::Syntactic,
                    });
                }
            }
        }
        let mut files = DependencyGraph::new();
        let ordered: Vec<&String> = common_core::sort::sorted_vec(file_deps.keys().collect());
        for path in ordered {
            let deps: Vec<String> =
                common_core::sort::sorted_vec(file_deps[path].iter().cloned().collect());
            files.register(path, &deps, std::slice::from_ref(path))?;
        }
        Ok(Self {
            files,
            symbol_defs,
            call_edges,
            import_edges,
        })
    }

    /// Transitive dependents closure including the seeds (sorted). Unit of
    /// staleness: touching a file invalidates its dependents, not the
    /// workspace.
    #[must_use]
    pub fn dependents_closure(&self, paths: &[String]) -> Vec<String> {
        let mut closure: HashSet<String> = paths.iter().cloned().collect();
        for path in paths {
            closure.extend(self.files.dependents_of(path));
        }
        common_core::sort::sorted_vec(closure.into_iter().collect())
    }

    /// Direct file dependencies (imports + call targets).
    #[must_use]
    pub fn file_dependencies(&self, path: &str) -> Vec<String> {
        self.files
            .deps_of(&path.to_string())
            .map(|deps| common_core::sort::sorted_vec(deps.to_vec()))
            .unwrap_or_default()
    }

    /// Symbol definitions for a name.
    #[must_use]
    pub fn definitions_of(&self, symbol: &str) -> &[SymbolDef] {
        self.symbol_defs.get(symbol).map_or(&[], Vec::as_slice)
    }

    /// Owning packages for one symbol's definition sites: cross-crate
    /// attribution through the shared component table, sorted and
    /// deduped. Unknown files contribute nothing (fail-open).
    #[must_use]
    pub fn defining_crates(&self, workspace: &std::path::Path, symbol: &str) -> Vec<String> {
        let mut out = Vec::new();
        for def in self.definitions_of(symbol) {
            if let Some(package) = crate_package_for_def_file(workspace, &def.file) {
                if !out.contains(&package) {
                    out.push(package);
                }
            }
        }
        out.sort();
        out
    }

    /// Test files exercising one named item: test-path files whose
    /// recorded references name the item — exact callee matches plus
    /// import specifiers whose final segment names it (structured
    /// segments, never token substrings). Unresolved callees are
    /// included when named: resolution is a separate axis, tiered on
    /// the edge itself.
    #[must_use]
    pub fn tests_touching(&self, item: &str) -> Vec<String> {
        if item.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for edge in &self.call_edges {
            if edge.callee == item
                && crate::offload::is_test_path(std::path::Path::new(&edge.caller_file))
                && !out.contains(&edge.caller_file)
            {
                out.push(edge.caller_file.clone());
            }
        }
        for edge in &self.import_edges {
            if specifier_names(&edge.specifier)
                .last()
                .is_some_and(|name| name == item)
                && crate::offload::is_test_path(std::path::Path::new(&edge.importer))
                && !out.contains(&edge.importer)
            {
                out.push(edge.importer.clone());
            }
        }
        out.sort();
        out
    }

    /// Test files exercising any of the changed files: test-path files
    /// whose recorded edges resolve into the changed set (call targets
    /// or import targets), plus import specifiers whose module segments
    /// name a changed file stem (structural fallback where the resolver
    /// does not cover `crate::` paths). Sorted, deduped. Callers
    /// without a hydrated graph keep the token-mention heuristic in
    /// `impact_report_with_tests`.
    #[must_use]
    pub fn tests_touching_files(&self, changed: &[String]) -> Vec<String> {
        let mut out = Vec::new();
        for edge in &self.call_edges {
            if !edge.callee_files.iter().any(|file| changed.contains(file)) {
                continue;
            }
            if crate::offload::is_test_path(std::path::Path::new(&edge.caller_file)) {
                out.push(edge.caller_file.clone());
            }
        }
        for edge in &self.import_edges {
            let resolves_into_changed = edge
                .resolved_file
                .as_ref()
                .is_some_and(|file| changed.contains(file));
            let structural = !resolves_into_changed
                && changed.iter().any(|file| {
                    file_stem(file).is_some_and(|stem| {
                        specifier_names(&edge.specifier).any(|segment| segment == stem)
                    })
                });
            if (resolves_into_changed || structural)
                && crate::offload::is_test_path(std::path::Path::new(&edge.importer))
            {
                out.push(edge.importer.clone());
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// Depth-1 context expansion over the hydrated graph: for each
    /// anchor, its direct dependents (single hop — never transitive)
    /// plus its direct dependencies (resolved import targets and call
    /// targets), each with provenance. Unresolved specifiers name no
    /// file and contribute nothing. Deterministic (sorted); empty
    /// anchors expand to empty.
    #[must_use]
    pub fn expand_shallow(&self, anchors: &[String]) -> Vec<ContextEdge> {
        let mut edges: Vec<ContextEdge> = Vec::new();
        for anchor in anchors {
            for dependent in self.files.direct_dependents(anchor) {
                for edge in self.import_edges.iter().filter(|edge| {
                    edge.importer == dependent && edge.resolved_file.as_deref() == Some(anchor)
                }) {
                    edges.push(ContextEdge {
                        file: dependent.clone(),
                        anchor: anchor.clone(),
                        direction: ContextDirection::Dependent,
                        family: ContextFamily::Import,
                        via: edge.specifier.clone(),
                        resolution: ResolutionMethod::Unique,
                        tier: edge.tier,
                    });
                }
                for edge in self.call_edges.iter().filter(|edge| {
                    edge.caller_file == dependent
                        && edge.callee_files.iter().any(|file| file == anchor)
                }) {
                    edges.push(ContextEdge {
                        file: dependent.clone(),
                        anchor: anchor.clone(),
                        direction: ContextDirection::Dependent,
                        family: ContextFamily::Call,
                        via: edge.callee.clone(),
                        resolution: edge.resolution,
                        tier: edge.tier,
                    });
                }
            }
            for edge in self.import_edges.iter().filter(|edge| {
                edge.importer.as_str() == anchor.as_str() && edge.resolved_file.is_some()
            }) {
                edges.push(ContextEdge {
                    file: edge.resolved_file.clone().unwrap_or_default(),
                    anchor: anchor.clone(),
                    direction: ContextDirection::Dependency,
                    family: ContextFamily::Import,
                    via: edge.specifier.clone(),
                    resolution: ResolutionMethod::Unique,
                    tier: edge.tier,
                });
            }
            for edge in self
                .call_edges
                .iter()
                .filter(|edge| edge.caller_file == *anchor)
            {
                for callee_file in &edge.callee_files {
                    edges.push(ContextEdge {
                        file: callee_file.clone(),
                        anchor: anchor.clone(),
                        direction: ContextDirection::Dependency,
                        family: ContextFamily::Call,
                        via: edge.callee.clone(),
                        resolution: edge.resolution,
                        tier: edge.tier,
                    });
                }
            }
        }
        common_core::sort::dedup_sorted(edges)
    }

    /// All call edges.
    #[must_use]
    pub fn call_edges(&self) -> &[CallEdge] {
        &self.call_edges
    }

    /// All import edges (resolved and unresolved).
    #[must_use]
    pub fn import_edges(&self) -> &[ImportEdge] {
        &self.import_edges
    }

    /// L4 re-rank: boost fused candidates by graph proximity to the fused
    /// anchors (top-3 by score), then role-coverage overlap as a
    /// tiebreak-scale epsilon. Deterministic for identical inputs.
    /// Skipped (RRF order preserved) when no graph edge touches the
    /// candidate set — layered-search skip discipline.
    pub fn rerank(&self, candidates: &mut [RecallCandidate], signals: &GraphQuerySignals) {
        if candidates.is_empty() {
            return;
        }
        let candidate_files: HashSet<&str> = candidates
            .iter()
            .map(|candidate| candidate.file.absolute_path.as_str())
            .collect();
        let touches = self.call_edges.iter().any(|edge| {
            candidate_files.contains(edge.caller_file.as_str())
                || edge
                    .callee_files
                    .iter()
                    .any(|file| candidate_files.contains(file.as_str()))
        }) || self.import_edges.iter().any(|edge| {
            candidate_files.contains(edge.importer.as_str())
                || edge
                    .resolved_file
                    .as_deref()
                    .is_some_and(|file| candidate_files.contains(file))
        });
        if !touches {
            return;
        }
        let mut anchors: Vec<usize> =
            common_core::sort::sorted_by_vec((0..candidates.len()).collect(), |&a, &b| {
                candidates[b]
                    .score
                    .partial_cmp(&candidates[a].score)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| candidates[a].id.cmp(&candidates[b].id))
            });
        anchors.truncate(3);
        let anchor_files: HashSet<&str> = anchors
            .iter()
            .map(|&index| candidates[index].file.absolute_path.as_str())
            .collect();
        let anchor_symbols: HashSet<String> = anchors
            .iter()
            .filter_map(|&index| candidate_symbol(&candidates[index]))
            .collect();
        let mut anchor_closure = HashSet::new();
        for file in &anchor_files {
            anchor_closure.insert((*file).to_string());
            for dependent in self.files.dependents_of(&(*file).to_string()) {
                anchor_closure.insert(dependent);
            }
        }
        let mut scored: Vec<(usize, f64, usize)> = Vec::with_capacity(candidates.len());
        for (index, candidate) in candidates.iter().enumerate() {
            // Structural applicability stays here (anchor/closure/scope are
            // graph-discipline decisions); the addition itself composes the
            // shared algebra (`crate::query::rrf::apply_boosts`).
            let mut boosts = Vec::with_capacity(3);
            let file = candidate.file.absolute_path.as_str();
            if anchor_files.contains(file) {
                boosts.push(L4_SAME_FILE_BOOST);
            } else if anchor_closure.contains(file) {
                boosts.push(L4_DEPENDENT_BOOST);
            }
            if let Some(symbol) = candidate_symbol(candidate) {
                if self.calls_anchor(candidate, &symbol, &anchors, candidates, &anchor_symbols) {
                    boosts.push(L4_CALL_BOOST);
                }
            }
            if Self::shares_anchor_scope(&anchors, candidates, candidate) {
                boosts.push(L4_SCOPE_BOOST);
            }
            let overlap = role_overlap(candidate, signals);
            // Local ordering key only: the composite magnitude plus the
            // structural boosts, sorted here and never stored back into
            // the candidate (composites never combine — see `RrfScore`).
            let boosted = crate::query::rrf::apply_boosts(candidate.score.value(), boosts);
            scored.push((index, boosted, overlap));
        }
        let scored = common_core::sort::sorted_by_vec(scored, |a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.2.cmp(&a.2))
                .then_with(|| candidates[a.0].id.cmp(&candidates[b.0].id))
        });
        // Reorder by the sorted permutation (candidates are few; the
        // clone keeps the rotation obviously correct and deterministic).
        let reordered: Vec<RecallCandidate> = scored
            .iter()
            .map(|(index, _, _)| candidates[*index].clone())
            .collect();
        candidates.clone_from_slice(&reordered);
    }

    fn calls_anchor(
        &self,
        candidate: &RecallCandidate,
        symbol: &str,
        anchors: &[usize],
        candidates: &[RecallCandidate],
        anchor_symbols: &HashSet<String>,
    ) -> bool {
        let file = &candidate.file.absolute_path;
        // Candidate calls an anchor symbol, or an anchor calls the candidate.
        for edge in &self.call_edges {
            if &edge.caller_file == file
                && edge.caller_symbol.as_deref() == Some(symbol)
                && anchor_symbols.contains(&edge.callee)
            {
                return true;
            }
        }
        for &anchor in anchors {
            let anchor_file = &candidates[anchor].file.absolute_path;
            let Some(anchor_symbol) = candidate_symbol(&candidates[anchor]) else {
                continue;
            };
            for edge in &self.call_edges {
                if &edge.caller_file == anchor_file
                    && edge.caller_symbol.as_deref() == Some(anchor_symbol.as_str())
                    && edge.callee == symbol
                {
                    return true;
                }
            }
        }
        false
    }

    fn shares_anchor_scope(
        anchors: &[usize],
        candidates: &[RecallCandidate],
        candidate: &RecallCandidate,
    ) -> bool {
        let Some(scope) = candidate_scope(candidate) else {
            return false;
        };
        anchors.iter().any(|&anchor| {
            candidate_scope(&candidates[anchor]).is_some_and(|anchor_scope| anchor_scope == scope)
        })
    }
}

fn candidate_symbol(candidate: &RecallCandidate) -> Option<String> {
    match &candidate.entity.metadata {
        Some(EntityMetadata::Code { symbol_name, .. }) => symbol_name.clone(),
        _ => None,
    }
}

fn candidate_scope(candidate: &RecallCandidate) -> Option<String> {
    match &candidate.entity.metadata {
        Some(EntityMetadata::Code { scope, .. } | EntityMetadata::Markdown { scope, .. }) => {
            scope.clone()
        }
        _ => None,
    }
}

/// Role-coverage overlap: query predicate/role lemmas ∩ candidate
/// symbol/scope/file-stem tokens (tiebreak scale).
fn role_overlap(candidate: &RecallCandidate, signals: &GraphQuerySignals) -> usize {
    let mut tokens = HashSet::new();
    if let Some(symbol) = candidate_symbol(candidate) {
        tokens.extend(split_tokens(&symbol));
    }
    if let Some(scope) = candidate_scope(candidate) {
        tokens.extend(split_tokens(&scope));
    }
    if let Some(stem) = Path::new(&candidate.file.absolute_path)
        .file_stem()
        .and_then(|stem| stem.to_str())
    {
        tokens.extend(split_tokens(stem));
    }
    signals
        .predicate
        .iter()
        .chain(signals.roles.iter())
        .filter(|lemma| tokens.contains(lemma.as_str()))
        .count()
}

/// Lexical file index for one assembly: normalized lookup over the
/// file set plus the crate-root and dir-name tables the Rust path
/// arms probe. Built once per `assemble`, never per edge.
struct KnownIndex {
    /// Normalized paths (lookup set).
    normalized: HashSet<String>,
    /// Normalized path to the original spelling (first-seen wins).
    original: HashMap<String, String>,
    /// Crate src roots (normalized): dirs directly containing a known
    /// `lib.rs` or `main.rs` entry file.
    crate_roots: Vec<String>,
    /// Normalized dir name to sorted normalized dir paths.
    dirs_by_name: HashMap<String, Vec<String>>,
}

impl KnownIndex {
    fn build(paths: impl Iterator<Item = String>) -> Self {
        let mut original: HashMap<String, String> = HashMap::new();
        for path in paths {
            original.entry(normalize_separators(&path)).or_insert(path);
        }
        let normalized: HashSet<String> = original.keys().cloned().collect();
        let mut crate_roots = Vec::new();
        for normalized in original.keys() {
            let file_name = Path::new(normalized)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            if file_name == "lib.rs" || file_name == "main.rs" {
                if let Some(parent) = Path::new(normalized).parent().and_then(|p| p.to_str()) {
                    if !crate_roots.contains(&parent.to_string()) {
                        crate_roots.push(parent.to_string());
                    }
                }
            }
        }
        crate_roots.sort();
        let mut dirs_by_name: HashMap<String, Vec<String>> = HashMap::new();
        for normalized in original.keys() {
            let mut current = Path::new(normalized);
            while let Some(parent) = current.parent().and_then(|p| p.to_str()) {
                if parent.is_empty() || parent == "/" {
                    break;
                }
                if let Some(name) = Path::new(parent).file_name().and_then(|n| n.to_str()) {
                    let key = name.to_lowercase().replace('-', "_");
                    let entry: &mut Vec<String> = dirs_by_name.entry(key).or_default();
                    if !entry.contains(&parent.to_string()) {
                        entry.push(parent.to_string());
                    }
                }
                current = Path::new(parent);
            }
        }
        for dirs in dirs_by_name.values_mut() {
            dirs.sort();
        }
        Self {
            normalized,
            original,
            crate_roots,
            dirs_by_name,
        }
    }

    /// Original spellings for one normalized prefix, probe-table order.
    /// Composes the shared probe table (never a second copy of it).
    fn hits(&self, normalized: &str) -> Vec<String> {
        probe_candidates(normalized)
            .into_iter()
            .filter_map(|hit| {
                self.normalized
                    .contains(&hit)
                    .then(|| self.original.get(&hit).cloned())
                    .flatten()
            })
            .collect::<Vec<_>>()
    }

    /// Crate src root containing one normalized file, deepest wins.
    fn crate_root_for(&self, normalized_file: &str) -> Option<&str> {
        self.crate_roots
            .iter()
            .filter(|root| {
                normalized_file == root.as_str() || normalized_file.starts_with(&format!("{root}/"))
            })
            .max_by_key(|root| root.len())
            .map(String::as_str)
    }
}

/// Extension/index variants for one normalized module prefix, table
/// order (`.ts` wins over `.py`, `index.ts` before `__init__.py`).
/// Single home behind `probe_path` and the index-aware resolver —
/// never a second table.
fn probe_candidates(normalized: &str) -> Vec<String> {
    let mut out = vec![normalized.to_string()];
    for suffixed in [
        ".ts",
        ".tsx",
        ".js",
        ".py",
        ".rs",
        ".go",
        ".java",
        ".c",
        "/index.ts",
        "/index.js",
        "/mod.rs",
        "/__init__.py",
    ] {
        out.push(format!("{normalized}{suffixed}"));
    }
    out
}

/// Import specifier as module segments (`crate::a::target_a` →
/// `crate`, `a`, `target_a`): the grammar's own segmentation, so a
/// changed file's stem matches only whole segments, never substrings.
fn specifier_names(specifier: &str) -> impl Iterator<Item = &str> {
    specifier
        .split([':', '/', '.'])
        .filter(|segment| !segment.is_empty())
}

/// File stem for specifier matching (`/repo/src/a.rs` → `a`):
/// the module unit a `crate::a::…` import names.
fn file_stem(path: &str) -> Option<&str> {
    Path::new(path).file_stem().and_then(|stem| stem.to_str())
}

/// Resolve an import specifier to a workspace file (best effort):
/// `mod:` declarations, `self::`/`super::`/`crate::` paths, workspace
/// crate first segments, relative paths with extension/index probing,
/// then root-anchored and dotted-module probing. `None` records the
/// edge as unresolved (never dropped). Returned paths keep the
/// original spelling of the file set, so resolved targets compare
/// equal with anchors and dependents elsewhere.
///
/// Control group (never resolved, never guessed): bare single
/// identifiers (`Serialize`, `_`), `std::`/`core::`/third-party first
/// segments with no workspace dir, rootless `crate::` paths, and any
/// multi-hit probe (ambiguity reads as unresolved).
fn resolve_import(
    importer: &str,
    specifier: &str,
    roots: &[String],
    known: &KnownIndex,
) -> Option<String> {
    if let Some(module) = specifier.strip_prefix("mod:") {
        return probe_module_file(importer, module, known);
    }
    let cleaned = sanitize_specifier(specifier);
    if cleaned.is_empty() {
        return None;
    }
    // Bare single identifiers never name files: matching them against
    // file stems would turn every `HashSet` into hundreds of edges
    // (the ambiguity flood the merge discipline refuses).
    if !cleaned.contains("::") && !cleaned.contains('/') && !cleaned.contains('.') {
        return None;
    }
    if cleaned.contains("::") {
        if let Some(hit) = resolve_rust_path(importer, &cleaned, known) {
            return Some(hit);
        }
        // A `::` specifier no Rust arm claims falls through to the
        // lexical arms below (dotted/root-anchored probing); external
        // paths simply miss there.
    }
    let importer_n = normalize_separators(importer);
    let importer_dir = Path::new(&importer_n)
        .parent()
        .and_then(|parent| parent.to_str())
        .unwrap_or("/");
    // Relative specifiers resolve against the importer directory.
    if cleaned.starts_with("./") || cleaned.starts_with("../") || cleaned == "." || cleaned == ".."
    {
        let base = Path::new(importer_dir);
        return first_hit([base.join(&cleaned).to_string_lossy().into_owned()], known);
    }
    // Dotted modules (`pkg.sub`) probe as relative segments first.
    if cleaned.contains('.')
        && !cleaned.contains('/')
        && Path::new(&cleaned)
            .extension()
            .is_none_or(std::ffi::OsStr::is_empty)
    {
        let relative = cleaned.replace('.', "/");
        if let Some(hit) = first_hit(
            [Path::new(importer_dir)
                .join(&relative)
                .to_string_lossy()
                .into_owned()],
            known,
        ) {
            return Some(hit);
        }
    }
    // Root-anchored probing (importer-relative dotted, roots, bare name).
    let mut bases = vec![importer_dir.to_string()];
    bases.extend(roots.iter().cloned());
    let mut prefixes = Vec::new();
    for root in &bases {
        let base = PathBuf::from(root);
        prefixes.push(base.join(&cleaned).to_string_lossy().into_owned());
        prefixes.push(
            base.join(cleaned.replace('.', "/"))
                .to_string_lossy()
                .into_owned(),
        );
        prefixes.push(
            base.join(cleaned.replace("::", "/"))
                .to_string_lossy()
                .into_owned(),
        );
    }
    first_hit(prefixes, known)
}

/// First hit wins (the historical probing discipline for lexical
/// arms): the earliest probe-table hit in candidate order. Composes
/// the pinned `probe_path` primitive over the normalized set, then
/// maps back to the original spelling.
fn first_hit(prefixes: impl IntoIterator<Item = String>, known: &KnownIndex) -> Option<String> {
    for prefix in prefixes {
        let normalized = normalize_separators(&prefix);
        if let Some(hit) = probe_path(Path::new(&normalized), &known.normalized) {
            if let Some(original) = known.original.get(&hit) {
                return Some(original.clone());
            }
        }
    }
    None
}

/// Exactly-one-hit resolution over normalized prefixes, longest
/// prefix first: zero or several hits read as unresolved, never a
/// guess. The file-level graph names files, so a trailing item
/// segment (`...::Item` living in its parent module file) resolves
/// through the shorter prefix holding it.
fn unique_hit(prefixes: &[String], known: &KnownIndex) -> Option<String> {
    let mut hits = Vec::new();
    for prefix in prefixes {
        hits = known.hits(prefix);
        if !hits.is_empty() {
            break;
        }
    }
    if hits.len() == 1 {
        hits.into_iter().next()
    } else {
        None
    }
}

/// Longest-prefix chain over one base dir: `a::b::Item` tries
/// `base/a/b/Item`, then `base/a/b`, then `base/a` — the module file
/// holding the trailing item wins through its shorter prefix.
fn resolve_prefix_chain(base: &str, segments: &[&str], known: &KnownIndex) -> Option<String> {
    let mut prefixes = Vec::new();
    for len in (1..=segments.len()).rev() {
        prefixes.push(format!("{base}/{}", segments[..len].join("/")));
    }
    unique_hit(&prefixes, known)
}

/// Longest-prefix chain over several base dirs: every base probes
/// every prefix length; ambiguity across bases or within one prefix
/// reads as unresolved.
fn resolve_prefix_chain_multi(
    bases: &[String],
    segments: &[&str],
    known: &KnownIndex,
) -> Option<String> {
    for len in (1..=segments.len()).rev() {
        let mut hits = Vec::new();
        for base in bases {
            for hit in known.hits(&format!("{base}/{}", segments[..len].join("/"))) {
                if !hits.contains(&hit) {
                    hits.push(hit);
                }
            }
        }
        if !hits.is_empty() {
            return if hits.len() == 1 {
                hits.into_iter().next()
            } else {
                None
            };
        }
    }
    None
}

/// Crate entry file for one src root (`lib.rs` else `main.rs`):
/// what `crate::*` and top-level `crate::Item` name. Several
/// entries read as ambiguous, never a guess.
fn entry_file_for_root(root: &str, known: &KnownIndex) -> Option<String> {
    unique_hit(
        &[format!("{root}/lib.rs"), format!("{root}/main.rs")],
        known,
    )
}

/// Module file for one directory: `<parent>/<name>.rs` else
/// `<dir>/mod.rs`. What `super` and `super::*` name.
fn module_file_for_dir(dir: &str, known: &KnownIndex) -> Option<String> {
    let parent = Path::new(dir)
        .parent()
        .and_then(|p| p.to_str())
        .unwrap_or("/");
    let name = Path::new(dir)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    if name.is_empty() {
        return None;
    }
    unique_hit(
        &[format!("{parent}/{name}.rs"), format!("{dir}/mod.rs")],
        known,
    )
}

/// Module-root files (`mod.rs`, `lib.rs`, `main.rs`): the file's
/// module namespace is its own directory. Any other file is a
/// submodule whose children live one level down.
fn is_module_root_file(importer: &str) -> bool {
    let normalized = normalize_separators(importer);
    let name = Path::new(&normalized)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    name == "mod.rs" || name == "lib.rs" || name == "main.rs"
}

/// Lexically ascend one directory, clamped at the filesystem root.
fn ascend_dir(dir: &str) -> String {
    if dir == "/" || dir.is_empty() {
        return "/".to_string();
    }
    Path::new(dir)
        .parent()
        .and_then(|parent| parent.to_str())
        .map_or_else(|| "/".to_string(), str::to_string)
}

/// Rust path arms (`self::`, `super::`, `crate::`, workspace-crate
/// first segments): pure lexical probing over the file set, no
/// analyzer, no build. External first segments simply miss.
fn resolve_rust_path(importer: &str, cleaned: &str, known: &KnownIndex) -> Option<String> {
    let importer_n = normalize_separators(importer);
    let importer_dir = Path::new(&importer_n)
        .parent()
        .and_then(|parent| parent.to_str())
        .unwrap_or("/");
    // `self::`/`super::` chains share one base computation.
    let mut rest = cleaned;
    let mut ups = 0usize;
    let mut anchored = false;
    loop {
        if let Some(tail) = rest.strip_prefix("self::") {
            anchored = true;
            rest = tail;
        } else if let Some(tail) = rest.strip_prefix("super::") {
            anchored = true;
            ups += 1;
            rest = tail;
        } else {
            break;
        }
    }
    if anchored {
        // Anchor dir for `ups` levels: `super::X` names X in the
        // parent module's namespace, which is the importer dir itself
        // (siblings beside a submodule file, children beside a
        // module-root file); each further level ascends once.
        let mut base = importer_dir.to_string();
        if ups == 0 {
            if rest.is_empty() || rest == "*" {
                // `self` alone names the current module file: a
                // self-edge, never a dependency.
                return None;
            }
            if !is_module_root_file(importer) {
                // Submodule file: children live under `<dir>/<stem>/`.
                if let Some(stem) = Path::new(&importer_n)
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                {
                    base = format!("{base}/{stem}");
                }
            }
        } else {
            for _ in 1..ups {
                base = ascend_dir(&base);
            }
            if rest.is_empty() || rest == "*" {
                return module_file_for_dir(&base, known);
            }
        }
        let segments: Vec<&str> = rest.split("::").collect();
        if let Some(hit) = resolve_prefix_chain(&base, &segments, known) {
            return Some(hit);
        }
        // Single-segment item living in the anchor module file itself.
        if segments.len() == 1 {
            return module_file_for_dir(&base, known);
        }
        return None;
    }
    // `crate::` paths anchor at the containing crate src root.
    if let Some(tail) = cleaned.strip_prefix("crate::") {
        let root = known.crate_root_for(&importer_n)?;
        if tail.is_empty() || tail == "*" {
            return entry_file_for_root(root, known);
        }
        let segments: Vec<&str> = tail.split("::").collect();
        if let Some(hit) = resolve_prefix_chain(root, &segments, known) {
            return Some(hit);
        }
        if segments.len() == 1 {
            return entry_file_for_root(root, known);
        }
        return None;
    }
    // Workspace-crate first segments (`fluent_wvr::…`): dirs carrying
    // the normalized name anchor the remainder, under themselves and
    // under their `src/` child. Anything else (std, third-party,
    // unknown) misses — never guessed.
    let first = cleaned.split("::").next().unwrap_or("");
    let key = first.to_lowercase().replace('-', "_");
    let dirs = known.dirs_by_name.get(&key)?;
    let mut bases = Vec::new();
    for dir in dirs {
        bases.push(dir.clone());
        bases.push(format!("{dir}/src"));
    }
    let tail = cleaned[first.len() + 2..].split("::").collect::<Vec<_>>();
    resolve_prefix_chain_multi(&bases, &tail, known)
}

/// Strip statement wrappers the extractor leaves behind (`use `,
/// trailing `;`): `use super::*;` arrives whole and must still anchor.
fn sanitize_specifier(specifier: &str) -> String {
    let mut out = specifier.trim().to_string();
    if let Some(tail) = out.strip_prefix("use ") {
        out = tail.trim().to_string();
    }
    out.trim_end_matches(';').trim().to_string()
}

/// Rust `mod child;` (or `crate::a::b` paths) to sibling files.
fn probe_module_file(importer: &str, module: &str, known: &KnownIndex) -> Option<String> {
    let importer_n = normalize_separators(importer);
    let dir = Path::new(&importer_n)
        .parent()
        .and_then(|parent| parent.to_str())
        .unwrap_or("/");
    first_hit(
        [
            format!("{dir}/{module}.rs"),
            format!("{dir}/{module}/mod.rs"),
        ],
        known,
    )
}

/// Probe a path with extension and index variants against known files.
/// Pinned shape (characterization tests): normalize the candidate,
/// probe the table in order against the set as given.
pub(crate) fn probe_path(candidate: &Path, known_files: &HashSet<String>) -> Option<String> {
    probe_candidates(&normalize_separators(&candidate.to_string_lossy()))
        .into_iter()
        .find(|hit| known_files.contains(hit))
}

pub(crate) fn normalize_separators(path: &str) -> String {
    // Lexical clean (no I/O): collapse `.`/`..` and `/` separators.
    // Delegates to the canonical `common_core::path::normalize_lexical`,
    // then re-roots relative inputs at `/` — the historical shape of this
    // helper (probe candidates are absolute, so this only pins the
    // relative/empty edge). Byte-for-byte with the pre-extraction body.
    let normalized = common_core::path::normalize_lexical(path);
    if normalized.starts_with('/') {
        normalized
    } else if normalized.is_empty() {
        "/".to_string()
    } else {
        format!("/{normalized}")
    }
}

#[cfg(test)]
#[path = "../tests/graph_index.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/graph_single_harvest.rs"]
mod single_harvest_tests;

#[cfg(test)]
#[path = "../tests/graph_resolution_labels.rs"]
mod resolution_labels_tests;

#[cfg(test)]
#[path = "../tests/graph_accuracy.rs"]
mod graph_accuracy_tests;
