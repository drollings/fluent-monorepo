//! Hybrid recall pipeline: plan validation, adaptive recall loop,
//! force-track, and materialization. Ports zvec
//! `engine/pipeline/search/index.ts` (`searchWorkspaceIndex` core:
//! `validateSearchPlan`, `collectAdaptiveRecall`, `buildRecallRoutes`,
//! `forceTrackEntity`, fusion slice, `candidateToHit`).
//!
//! Storage and embedding arrive as injected seams (`RecallStorage`,
//! `EmbeddingProvider`); the hermetic fake in `tests/query_recall.rs`
//! plays the `createFixture` role for the verbatim ports.

use std::collections::{HashMap, HashSet};

use crate::query::fusion::{
    apply_limit_and_track, build_hit, fuse_candidates, RecallCandidate, RecallEvidence,
    TimingCollector,
};
use crate::query::glob::{resolve_file_type_patterns, CompiledFileFilter, FileTypePatterns};
use crate::search_constants::{
    recall_target_candidate_count, DEFAULT_LIMIT, RECALL_GROWTH_FACTOR, RECALL_INITIAL_DEPTH,
    RECALL_MAX_DEPTH,
};
use crate::search_types::{
    public_entity_id, CodeSymbolType, Entity, EntityFragment, FileInfo, RecallPath,
    ResolvedSearchPlan, ResolvedSearchPlanRoute, RrfScore, SearchHit, SearchPlan,
    SearchPlanRouteMode, SearchRecallTrace, StorageFilter, StorageHit, TimingEntry,
};

pub use super::plan::{codes, validate_search_plan, RecallError};

/// Index storage contract for the recall loop: lexical + vector + lemma
/// recall, entity lookup, file listing. The P1 GuidanceSearchDb adapter and the
/// hermetic fake both implement it.
pub trait RecallStorage: Send + Sync {
    /// All indexed files (filter resolution input).
    fn list_files(&self) -> Result<Vec<FileInfo>, RecallError>;
    /// Ranked lexical recall (1-based storage ranks, best first).
    fn search_fts(
        &self,
        query: &str,
        limit: usize,
        filter: &StorageFilter,
    ) -> Result<Vec<StorageHit>, RecallError>;
    /// Ranked vector recall over a query embedding.
    fn search_vector(
        &self,
        embedding: &[f32],
        limit: usize,
        filter: &StorageFilter,
    ) -> Result<Vec<StorageHit>, RecallError>;
    /// Lemma-token lookup (fragment ids carrying any listed lemma).
    fn search_lemmas(
        &self,
        lemmas: &[String],
        limit: usize,
        filter: &StorageFilter,
    ) -> Result<Vec<StorageHit>, RecallError>;
    /// Phrase postings for one entity: identity units the
    /// corroboration join reads (empty default keeps fakes valid).
    fn phrases_for_entity(&self, _entity_id: &str) -> Result<Vec<String>, RecallError> {
        Ok(Vec::new())
    }
    /// Batched phrase postings for many entities in one round trip.
    /// Defaults to per-entity calls so existing fakes stay valid.
    fn phrases_for_entities(
        &self,
        entity_ids: &[String],
    ) -> Result<HashMap<String, Vec<String>>, RecallError> {
        let mut out = HashMap::new();
        for id in entity_ids {
            out.insert(id.clone(), self.phrases_for_entity(id)?);
        }
        Ok(out)
    }
    /// Phrase-identity discovery for rung 2 (empty default
    /// keeps fakes valid).
    fn search_phrases(
        &self,
        _subwords: &[String],
        _limit: usize,
        _filter: &StorageFilter,
    ) -> Result<Vec<StorageHit>, RecallError> {
        Ok(Vec::new())
    }
    /// Concept-vector discovery for rung 3 (empty default
    /// keeps fakes valid).
    fn search_concepts(
        &self,
        _query: &[f32],
        _limit: usize,
        _filter: &StorageFilter,
    ) -> Result<Vec<StorageHit>, RecallError> {
        Ok(Vec::new())
    }
    /// Generated-summary recall (fragment ids whose summary matches).
    /// Defaults to empty so existing fakes and adapters stay valid; the
    /// summary index serves it once the pass has projected summaries.
    fn search_summaries(
        &self,
        _query: &str,
        _limit: usize,
        _filter: &StorageFilter,
    ) -> Result<Vec<StorageHit>, RecallError> {
        Ok(Vec::new())
    }
    /// Call-graph recall (fragments in files whose recorded calls name
    /// the symbol). Defaults to empty; the fragment index serves it.
    fn search_callers(
        &self,
        _symbol: &str,
        _limit: usize,
        _filter: &StorageFilter,
    ) -> Result<Vec<StorageHit>, RecallError> {
        Ok(Vec::new())
    }
    /// Entity + file lookup by public entity id.
    fn get_entity(&self, entity_id: &str) -> Result<Option<(Entity, FileInfo)>, RecallError>;
    /// Entities + files for one file id (diagnosis fallback).
    fn list_entities_by_file(&self, file_id: &str) -> Result<Vec<(Entity, FileInfo)>, RecallError>;
    /// Committed index generation, when the backend records one.
    /// Defaults to unknown so fakes and legacy adapters keep working;
    /// guarded reads refuse on unknown only when a caller requires it.
    fn stored_generation(&self) -> Option<String> {
        None
    }
}

/// Resolve the storage file allow-list: include matchers, exclude matchers,
/// glob/type selection, mtime window. `None` = no path selection.
/// Source: `resolveFilteredFileIds`.
#[must_use]
pub fn resolve_filtered_file_ids(
    files: &[FileInfo],
    plan: &ResolvedSearchPlan,
    types: &FileTypePatterns,
) -> Option<Vec<String>> {
    let includes = plan.include_paths.clone().unwrap_or_default();
    let excludes = plan.exclude_paths.clone().unwrap_or_default();
    let has_modified = plan.modified_after.is_some() || plan.modified_before.is_some();
    let has_selection = plan.globs.as_ref().is_some_and(|g| !g.is_empty())
        || plan
            .insensitive_globs
            .as_ref()
            .is_some_and(|g| !g.is_empty())
        || !types.include.is_empty()
        || !types.exclude.is_empty();
    if includes.is_empty() && excludes.is_empty() && !has_modified && !has_selection {
        return None;
    }
    let globs = plan.globs.clone().unwrap_or_default();
    let insensitive = plan.insensitive_globs.clone().unwrap_or_default();
    // Compile once per recall: per-file regex construction costs
    // ~ms in debug builds, so the naive per-file path burns seconds
    // over a thousand files. Same predicates, built once.
    let compiled = CompiledFileFilter::new(&includes, &excludes, &globs, &insensitive, types);
    Some(
        files
            .iter()
            .filter(|file| {
                compiled.matches(&file.relative_path) && matches_modified_time(file, plan)
            })
            .map(|file| file.id.clone())
            .collect(),
    )
}

/// Closed symbol-type name in zvec wire spelling (`"function"`, …).
/// Used by the GuidanceSearchDb adapter when pushing the filter into SQL.
#[must_use]
pub fn symbol_type_name(symbol: &CodeSymbolType) -> String {
    match symbol {
        CodeSymbolType::Module => "module",
        CodeSymbolType::Class => "class",
        CodeSymbolType::Interface => "interface",
        CodeSymbolType::Function => "function",
        CodeSymbolType::Value => "value",
        CodeSymbolType::Alias => "alias",
    }
    .to_string()
}

fn matches_modified_time(file: &FileInfo, plan: &ResolvedSearchPlan) -> bool {
    if let Some(after) = plan.modified_after {
        if file.last_modified_time < after {
            return false;
        }
    }
    if let Some(before) = plan.modified_before {
        if file.last_modified_time > before {
            return false;
        }
    }
    true
}

/// Recall output: resolved plan, ranked hits, force-tracked hit, timings.
#[derive(Debug)]
pub struct RecallOutput {
    /// Resolved plan.
    pub plan: ResolvedSearchPlan,
    /// Ranked hits (limit-cut, track-appended).
    pub hits: Vec<SearchHit>,
    /// Force-tracked hit, when requested.
    pub tracked_hit: Option<SearchHit>,
    /// Stage timings (`search_total` last).
    pub timings: Vec<TimingEntry>,
    /// Per-stage counters (rung fired, candidate flow). Collection
    /// only: never rendered, so serving output stays identical.
    pub stats: crate::stage_stats::RecallStats,
}

struct RecallRoute {
    id: String,
    mode: RecallPath,
    query: String,
    filter: StorageFilter,
    vector_route_id: Option<String>,
    /// Precomputed lemma lookup for `Lemma` routes.
    lemmas: Vec<String>,
}

/// Summary route mode: generated commentary participates additively,
/// never as source. Disabled by default; shadow observes without fusing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SummaryMode {
    /// Summary route off: zero extra work, byte-identical results.
    #[default]
    Disabled,
    /// Compute the route and log agreement; never fuse candidates.
    Shadow,
    /// Fuse summary candidates; citations stay source ranges.
    Act,
}

/// Serving surface a recall plan runs on. Moved here from the CLI
/// search shell so every surface constructs its policy from one
/// mapping instead of copying the derivation per call site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchMode {
    /// Ordered rungs (precise → phrase → vector) with abstention
    /// flow; RRF survives only within the precise rung.
    #[default]
    Fuse,
    /// Lexical rungs only (precise FTS, then phrase corroboration
    /// on abstention); never approximate.
    Fts,
    /// Vector route only (declines without an embedder).
    Vector,
    /// Standalone managed-rg L0 (never fused, index-independent).
    Rg,
}

/// Additive recall policy: behavior beyond the deterministic routes.
/// `run_recall` keeps the disabled default for existing callers.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RecallPolicy {
    /// Summary route mode.
    pub summary: SummaryMode,
    /// Relevance gate within each rung (keep-all default).
    pub gate: super::gate::RecallGate,
    /// File-diversity cap: best-ranked rows kept per file (`None`
    /// disables). A task-value/diversity knob, calibrated before
    /// production enable — never a confidence signal.
    pub file_cap: Option<usize>,
}

impl RecallPolicy {
    /// Term-floor policy for interactive search: `min_matched_terms`
    /// derived from the plan's distinct significant terms (half,
    /// clamped `[1, 3]` via `scaled_min_terms`); the vector-margin
    /// axis stays keep-all so this variant moves only the grounding
    /// axis. Term-free plans stay keep-all.
    #[must_use]
    pub fn term_gated(plan: &SearchPlan) -> Self {
        let mut seen = std::collections::HashSet::new();
        let mut count = 0_usize;
        for route in &plan.routes {
            for term in super::funnel::significant_terms(&route.query) {
                if seen.insert(term) {
                    count += 1;
                }
            }
        }
        Self {
            summary: SummaryMode::Disabled,
            gate: super::gate::RecallGate {
                min_matched_terms: super::gate::scaled_min_terms(count),
                vector_margin: 1.0,
                fail_open: true,
            },
            // Diversity cap engages only via explicit calibration;
            // gated policies stay uncapped until then.
            file_cap: None,
        }
    }

    /// Recall policy for one serving surface (single home for the
    /// Fuse/Vector/Fts/Rg mapping; moved from the CLI search shell,
    /// not copied). Fuse and FTS run the term floor strict: junk-only
    /// sets empty instead of citing junk. Vector keeps the floor but
    /// fail-open: mixed sets narrow, pure-junk sets stay, because a
    /// semantic hit is supposed to mention no query terms and the
    /// mode doubles as the raw-ANN inspection path. Rg never fuses.
    /// The Fuse arm caps files at one best row each (uniform
    /// sub-MDE gains, zero class regressions, invariant controls);
    /// the single-route arms stay uncapped.
    #[must_use]
    pub fn for_surface(plan: &SearchPlan, mode: SearchMode) -> Self {
        match mode {
            // Fuse and FTS run the term floor strict: junk-only sets
            // empty instead of citing junk.
            SearchMode::Fuse => {
                let mut policy = Self::term_gated(plan);
                policy.gate.fail_open = false;
                policy.file_cap = Some(1);
                policy
            }
            SearchMode::Fts => {
                let mut policy = Self::term_gated(plan);
                policy.gate.fail_open = false;
                policy
            }
            SearchMode::Vector => Self::term_gated(plan),
            SearchMode::Rg => Self::default(),
        }
    }
}

/// Run the hybrid recall pipeline end to end. Source: `searchWorkspaceIndex`.
/// Lemma discovery is gone: no lemma route runs, so lemma-only
/// fragments never enter the set (pinned by mechanism test).
pub fn run_recall(
    plan: &SearchPlan,
    storage: &dyn RecallStorage,
    embedder: Option<&dyn fluent_llm::embeddings::EmbeddingProvider>,
    nlp: Option<&spacy_rs::pipeline::NlpPipeline>,
) -> Result<RecallOutput, RecallError> {
    run_recall_with_policy(plan, storage, embedder, nlp, RecallPolicy::default())
}

/// Policy-aware recall: `run_recall` with an explicit [`RecallPolicy`].
/// `Shadow` computes the summary route for agreement logging without
/// fusing; `Act` fuses summary candidates with source-only citations.
///
/// Ordered rungs with abstention flow (fused-shape plans only).
/// First non-empty candidate set wins; errors abort.
pub fn run_recall_with_policy(
    plan: &SearchPlan,
    storage: &dyn RecallStorage,
    embedder: Option<&dyn fluent_llm::embeddings::EmbeddingProvider>,
    nlp: Option<&spacy_rs::pipeline::NlpPipeline>,
    policy: RecallPolicy,
) -> Result<RecallOutput, RecallError> {
    let _recall = crate::profile::Phase::new("recall.query");
    let mut timings = TimingCollector::new();
    let normalized = validate_search_plan(plan)?;
    timings.record("search_plan");
    let limit = normalized.limit.unwrap_or(DEFAULT_LIMIT);
    let trace = normalized.trace || normalized.track_entity_id.is_some();
    let types = resolve_file_type_patterns(
        &normalized.file_types.clone().unwrap_or_default(),
        &normalized.excluded_file_types.clone().unwrap_or_default(),
    )?;
    timings.record("search_file_types");
    let files = storage.list_files()?;
    let file_ids = resolve_filtered_file_ids(&files, &normalized, &types);
    let symbol_types = normalized.symbol_types.clone().unwrap_or_default();
    let filter = StorageFilter {
        file_ids,
        symbol_types,
        ..Default::default()
    };
    timings.record("search_filter");
    let has_searchable_files = !filter_matches_no_files(&filter);
    // The ladder engages whenever precise routes exist: rung 1 runs
    // them, rung 2 corroborates on abstention, rung 3 needs a Vector
    // route on top (conceptual intent only). Single-vector plans keep
    // their single rung; the vector backend stays explicit.
    let has_precise = normalized
        .routes
        .iter()
        .any(|route| route.mode != SearchPlanRouteMode::Vector);
    let outcome = if has_precise {
        run_ladder(
            &normalized,
            &filter,
            has_searchable_files,
            limit,
            storage,
            embedder,
            nlp,
            policy,
            &mut timings,
        )?
    } else {
        run_single_rung(
            &normalized,
            &filter,
            has_searchable_files,
            limit,
            storage,
            embedder,
            nlp,
            policy,
            &mut timings,
        )?
    };
    // Counters ride the single construction site: what the ladder
    // fired and how many candidates each cut kept. Never rendered.
    let mut stats = match &outcome {
        Some(firing) => crate::stage_stats::RecallStats {
            rung: Some(firing.rung.clone()),
            candidates: firing.outcome.0.len(),
            gated: firing.gated,
            kept: 0,
            tie_break: Vec::new(),
        },
        None => crate::stage_stats::RecallStats::abstained(),
    };
    let (mut candidates, recall_depth, vector_by_route) =
        outcome.map(|firing| firing.outcome).unwrap_or_default();
    if let Some(tracked) = normalized.track_entity_id.clone() {
        force_track_entity(
            &tracked,
            &normalized.routes,
            &vector_by_route,
            recall_depth,
            &filter,
            storage,
            &mut candidates,
        )?;
    }
    timings.record("force_track");
    let fused = fuse_candidates(candidates.into_values().collect());
    // H-58: caller-evidence weight, scoped to caller-seeking plans by
    // construction (no graph route = identity, so non-relational
    // queries are byte-identical). Post-fuse pass like the scope
    // prior — the RRF kernel stays untouched.
    let has_graph_route = normalized
        .routes
        .iter()
        .any(|route| route.mode == crate::search_types::SearchPlanRouteMode::Graph);
    let fused = crate::query::fusion::apply_graph_vote_weight(fused, has_graph_route);
    timings.record("fusion");
    // Diversity cap (off by default): best per file, backfilled, so
    // one file cannot crowd the limit cut. Forced rows are exempt.
    let fused = match policy.file_cap {
        Some(per_file) => crate::query::fusion::cap_files_keep_best(fused, per_file),
        None => fused,
    };
    let visible = apply_limit_and_track(fused, limit, normalized.track_entity_id.as_deref());
    let hits: Vec<SearchHit> = visible
        .iter()
        .map(|candidate| build_hit(candidate, limit, trace))
        .collect();
    let tracked_hit = normalized
        .track_entity_id
        .as_deref()
        .and_then(|tracked| hits.iter().find(|hit| hit.entity.id == *tracked).cloned());
    timings.record("materialize");
    stats.kept = hits.len();
    // Shadow tie-break: score only, never reorder. Runs after the
    // served set is fixed so the probe stays proportional to what
    // the user sees; skipped entirely without a tie or embedder.
    stats.tie_break = match (
        embedder,
        normalized
            .routes
            .first()
            .and_then(|route| tie_group(&route.query, &hits)),
    ) {
        (Some(embedder), Some((query_text, ids))) => {
            let scores = score_tie_break(embedder, storage, &filter, &query_text, &ids);
            tracing::info!(
                target: "recall_tie_break",
                tied = ids.len(),
                scored = scores.len(),
                "shadow ANN scores for a lexical tie",
            );
            scores
        }
        _ => Vec::new(),
    };
    Ok(RecallOutput {
        plan: normalized,
        hits,
        tracked_hit,
        timings: timings.finish(),
        stats,
    })
}

/// ANN probe breadth for one tie group: bounded and constant, so a
/// many-way tie cannot turn the shadow probe into a full scan.
const TIE_BREAK_PROBE_LIMIT: usize = 50;

/// One lexically-tied exact-name group among the served hits: the
/// query names an identifier and two or more served hits share it as
/// their symbol (case-insensitive). Returns the query text plus the
/// tied entity ids in served order. Name matching is task-value
/// grouping (which rows the tie-break may one day reorder), never a
/// relevance verdict on the rows themselves.
pub(crate) fn tie_group(query: &str, hits: &[SearchHit]) -> Option<(String, Vec<String>)> {
    let names: Vec<String> = crate::query::tokens::symbol_names(query)
        .into_iter()
        .filter(|name| crate::query::tokens::is_identifier_shaped(name))
        .collect();
    for name in &names {
        let ids: Vec<String> = hits
            .iter()
            .filter(|hit| {
                matches!(
                    &hit.entity.metadata,
                    Some(crate::search_types::EntityMetadata::Code {
                        symbol_name: Some(symbol),
                        ..
                    }) if symbol.eq_ignore_ascii_case(name)
                )
            })
            .map(|hit| hit.entity.id.clone())
            .collect();
        if ids.len() >= 2 {
            return Some((query.to_string(), ids));
        }
    }
    None
}

/// Shadow ANN scores for one tie group: embed the query once, probe
/// the vector index, keep the scores for tied ids in served order.
/// Any failure (no embedder output, probe error, partial coverage)
/// degrades to fewer scores or none — fail-open, never an error.
pub(crate) fn score_tie_break(
    embedder: &dyn fluent_llm::embeddings::EmbeddingProvider,
    storage: &dyn RecallStorage,
    filter: &StorageFilter,
    query_text: &str,
    ids: &[String],
) -> Vec<(String, f64)> {
    let embedding = match embedder.embed(query_text) {
        Ok(embedding) if !embedding.is_empty() => embedding,
        _ => return Vec::new(),
    };
    let Ok(probed) = storage.search_vector(&embedding, TIE_BREAK_PROBE_LIMIT, filter) else {
        return Vec::new();
    };
    let scores: HashMap<String, f64> = probed
        .into_iter()
        .map(|hit| (hit.fragment.id, hit.score))
        .collect();
    ids.iter()
        .filter_map(|id| scores.get(id).map(|score| (id.clone(), *score)))
        .collect()
}

/// One rung's result: its candidate set, the depth it ran at,
/// and any query embeddings it computed (vector rung only).
type RungOutcome = (
    HashMap<String, RecallCandidate>,
    usize,
    HashMap<String, Vec<f32>>,
);

/// One fired rung: its name plus how many candidates the rung
/// gate removed. Names the winning arm the combinator accepted.
struct RungFiring {
    /// Fired rung (`precise`/`phrase`/`vector`/`single`).
    rung: String,
    /// Candidates removed by the rung gate.
    gated: usize,
    /// The accepted candidate set with depth and embeddings.
    outcome: RungOutcome,
}

/// Ladder for fused-shape plans: precise → phrase → vector.
/// First non-empty set wins via one combinator (no hand chain).
#[allow(clippy::too_many_arguments)]
fn run_ladder(
    normalized: &ResolvedSearchPlan,
    filter: &StorageFilter,
    has_searchable_files: bool,
    limit: usize,
    storage: &dyn RecallStorage,
    embedder: Option<&dyn fluent_llm::embeddings::EmbeddingProvider>,
    nlp: Option<&spacy_rs::pipeline::NlpPipeline>,
    policy: RecallPolicy,
    timings: &mut TimingCollector,
) -> Result<Option<RungFiring>, RecallError> {
    let outcome = fluent_concurrency::ladder::first_accept_in_order_sync(
        ["precise", "phrase", "vector"],
        |rung: &str| -> Result<Option<RungFiring>, RecallError> {
            match rung {
                "precise" => run_precise_rung(
                    normalized,
                    filter,
                    has_searchable_files,
                    limit,
                    storage,
                    nlp,
                    policy,
                ),
                "phrase" => run_phrase_rung(normalized, filter, limit, storage),
                _ => run_vector_rung(
                    normalized,
                    filter,
                    has_searchable_files,
                    limit,
                    storage,
                    embedder,
                    nlp,
                    policy,
                ),
            }
        },
        |_: &RecallError| true,
    )?;
    timings.record("recall");
    Ok(outcome)
}

/// Single-rung recall for single-route plans: the pre-ladder loop
/// verbatim, so those surfaces stay byte-identical.
#[allow(clippy::too_many_arguments)]
fn run_single_rung(
    normalized: &ResolvedSearchPlan,
    filter: &StorageFilter,
    has_searchable_files: bool,
    limit: usize,
    storage: &dyn RecallStorage,
    embedder: Option<&dyn fluent_llm::embeddings::EmbeddingProvider>,
    nlp: Option<&spacy_rs::pipeline::NlpPipeline>,
    policy: RecallPolicy,
    timings: &mut TimingCollector,
) -> Result<Option<RungFiring>, RecallError> {
    let vector_by_route = {
        let _embed_phase = crate::profile::Phase::new("recall.query_embed");
        if has_searchable_files && plan_uses_vector(normalized) {
            embed_vector_routes(&normalized.routes, embedder)?
        } else {
            HashMap::new()
        }
    };
    timings.record("query_embedding");
    let mut candidates: HashMap<String, RecallCandidate> = HashMap::new();
    let mut recall_depth = RECALL_INITIAL_DEPTH;
    if has_searchable_files {
        recall_depth = collect_adaptive_recall(
            normalized,
            filter,
            &vector_by_route,
            nlp,
            limit,
            storage,
            &mut candidates,
            policy,
        )?;
    }
    timings.record("recall");
    log_corroboration(&normalized.routes, &candidates, storage);
    let pre_gate = candidates.len();
    apply_gate_policy(&normalized.routes, &mut candidates, &policy);
    if candidates.is_empty() {
        return Ok(None);
    }
    Ok(Some(RungFiring {
        rung: "single".to_string(),
        gated: pre_gate.saturating_sub(candidates.len()),
        outcome: (candidates, recall_depth, vector_by_route),
    }))
}

/// Rung 1: precise routes (everything but vector) through the
/// adaptive loop plus gate. Empty (or file-less) abstains.
#[allow(clippy::too_many_arguments)]
fn run_precise_rung(
    normalized: &ResolvedSearchPlan,
    filter: &StorageFilter,
    has_searchable_files: bool,
    limit: usize,
    storage: &dyn RecallStorage,
    nlp: Option<&spacy_rs::pipeline::NlpPipeline>,
    policy: RecallPolicy,
) -> Result<Option<RungFiring>, RecallError> {
    if !has_searchable_files {
        return Ok(None);
    }
    let mut precise = normalized.clone();
    precise
        .routes
        .retain(|route| route.mode != SearchPlanRouteMode::Vector);
    if precise.routes.is_empty() {
        return Ok(None);
    }
    let mut candidates: HashMap<String, RecallCandidate> = HashMap::new();
    let depth = collect_adaptive_recall(
        &precise,
        filter,
        &HashMap::new(),
        nlp,
        limit,
        storage,
        &mut candidates,
        policy,
    )?;
    log_corroboration(&precise.routes, &candidates, storage);
    let pre_gate = candidates.len();
    apply_gate_policy(&precise.routes, &mut candidates, &policy);
    if candidates.is_empty() {
        return Ok(None);
    }
    Ok(Some(RungFiring {
        rung: "precise".to_string(),
        gated: pre_gate.saturating_sub(candidates.len()),
        outcome: (candidates, depth, HashMap::new()),
    }))
}

/// Rung 2: phrase-identity discovery on precise abstention. Query
/// subwords (camel-aware) must all appear in the entity's phrases;
/// full coverage keeps controls dark while rescuing symbols the
/// token-exact FTS misses.
fn run_phrase_rung(
    normalized: &ResolvedSearchPlan,
    filter: &StorageFilter,
    limit: usize,
    storage: &dyn RecallStorage,
) -> Result<Option<RungFiring>, RecallError> {
    let Some(query) = normalized.routes.first().map(|route| route.query.clone()) else {
        return Ok(None);
    };
    let subwords = crate::query::corroboration::corroboration_query_terms(&query);
    if subwords.is_empty() {
        return Ok(None);
    }
    let hits = storage.search_phrases(&subwords, limit, filter)?;
    if hits.is_empty() {
        return Ok(None);
    }
    let route = RecallRoute {
        id: "phrase".to_string(),
        mode: RecallPath::Phrase,
        query,
        filter: filter.clone(),
        vector_route_id: None,
        lemmas: Vec::new(),
    };
    let mut candidates: HashMap<String, RecallCandidate> = HashMap::new();
    add_recall_hits(&mut candidates, &hits, &route, storage, 0)?;
    if candidates.is_empty() {
        return Ok(None);
    }
    Ok(Some(RungFiring {
        rung: "phrase".to_string(),
        gated: 0,
        outcome: (candidates, limit, HashMap::new()),
    }))
}

/// Rung 3: concept-vector last resort for conceptual intent.
/// Runs only on rungs-1–2 abstention; needs no model (query
/// vector is deterministic). Results read approximate.
#[allow(clippy::too_many_arguments)]
fn run_vector_rung(
    normalized: &ResolvedSearchPlan,
    filter: &StorageFilter,
    has_searchable_files: bool,
    limit: usize,
    storage: &dyn RecallStorage,
    _embedder: Option<&dyn fluent_llm::embeddings::EmbeddingProvider>,
    _nlp: Option<&spacy_rs::pipeline::NlpPipeline>,
    _policy: RecallPolicy,
) -> Result<Option<RungFiring>, RecallError> {
    if !has_searchable_files {
        return Ok(None);
    }
    if !normalized
        .routes
        .iter()
        .any(|route| route.mode == SearchPlanRouteMode::Vector)
    {
        return Ok(None);
    }
    let Some(query) = normalized.routes.first().map(|route| route.query.clone()) else {
        return Ok(None);
    };
    let vector = crate::query::concept_vector::concept_query_vector(&query);
    if vector.iter().all(|value| *value == 0.0) {
        return Ok(None);
    }
    let hits = storage.search_concepts(&vector, limit, filter)?;
    // Similarity floor keeps controls dark: nearest-junk never
    // serves, however empty the earlier rungs are.
    let pre_floor = hits.len();
    let hits: Vec<StorageHit> = hits
        .into_iter()
        .filter(|hit| {
            hit.score >= f64::from(crate::query::concept_vector::CONCEPT_SIMILARITY_FLOOR)
        })
        .collect();
    if hits.is_empty() {
        return Ok(None);
    }
    let route = RecallRoute {
        id: "concept".to_string(),
        mode: RecallPath::Vector,
        query,
        filter: filter.clone(),
        vector_route_id: None,
        lemmas: Vec::new(),
    };
    let mut candidates: HashMap<String, RecallCandidate> = HashMap::new();
    add_recall_hits(&mut candidates, &hits, &route, storage, 0)?;
    if candidates.is_empty() {
        return Ok(None);
    }
    Ok(Some(RungFiring {
        rung: "vector".to_string(),
        gated: pre_floor.saturating_sub(hits.len()),
        outcome: (candidates, limit, HashMap::new()),
    }))
}

/// Gate the candidate set under the policy (strict drops junk-only
/// sets; fail-open keeps vector inspection sets). Shared by rungs.
fn apply_gate_policy(
    routes: &[ResolvedSearchPlanRoute],
    candidates: &mut HashMap<String, RecallCandidate>,
    policy: &RecallPolicy,
) {
    if policy.gate.is_keep_all() {
        return;
    }
    let mut seen = std::collections::HashSet::new();
    let mut gate_terms = Vec::new();
    for route in routes {
        for term in crate::query::funnel::significant_terms(&route.query) {
            if seen.insert(term.clone()) {
                gate_terms.push(term);
            }
        }
    }
    let report = crate::query::gate::apply_recall_gate(candidates, &gate_terms, &policy.gate);
    tracing::info!(
        target: "recall_gate",
        kept = report.kept,
        dropped = report.dropped,
        "relevance gate before fusion",
    );
}

/// Log the corroboration P-signal over one rung's set. Observe-only:
/// no serving decision consults it.
fn log_corroboration(
    routes: &[ResolvedSearchPlanRoute],
    candidates: &HashMap<String, RecallCandidate>,
    storage: &dyn RecallStorage,
) {
    if candidates.is_empty() {
        return;
    }
    let mut seen = std::collections::HashSet::new();
    let mut corroboration_terms = Vec::new();
    for route in routes {
        for term in crate::query::funnel::significant_terms(&route.query) {
            if seen.insert(term.clone()) {
                corroboration_terms.push(term);
            }
        }
    }
    if corroboration_terms.is_empty() {
        return;
    }
    let ids: Vec<String> = candidates.keys().cloned().collect();
    let phrases_by_entity = storage.phrases_for_entities(&ids).unwrap_or_default();
    let report = crate::query::corroboration::corroborate_set(
        &phrases_by_entity,
        &corroboration_terms,
        crate::query::corroboration::CORROBORATION_FLOOR,
        crate::query::corroboration::CORROBORATION_WINDOW,
    );
    tracing::info!(
        target: "corroboration",
        total = report.total,
        corroborated = report.corroborated,
        "corroboration over recall set",
    );
}

/// Guarded recall: refuse before reading when the backend reports a
/// generation different from the caller-computed expected value.
/// The check happens before any row is in hand, so a crash between
/// sidecar write and index commit can cost work but never serve a
/// mixed pair. `run_recall` keeps its shape for existing callers.
pub fn run_recall_guarded(
    plan: &SearchPlan,
    storage: &dyn RecallStorage,
    embedder: Option<&dyn fluent_llm::embeddings::EmbeddingProvider>,
    nlp: Option<&spacy_rs::pipeline::NlpPipeline>,
    expected_generation: &str,
) -> Result<RecallOutput, RecallError> {
    match storage.stored_generation() {
        Some(committed) if committed == expected_generation => {}
        _ => {
            return Err(RecallError::Db(format!(
                "index generation mismatch: expected {expected_generation}"
            )));
        }
    }
    run_recall(plan, storage, embedder, nlp)
}

fn plan_uses_vector(plan: &ResolvedSearchPlan) -> bool {
    plan.routes
        .iter()
        .any(|route| route.mode == SearchPlanRouteMode::Vector)
}

fn filter_matches_no_files(filter: &StorageFilter) -> bool {
    filter.file_ids.as_ref().is_some_and(Vec::is_empty)
}

/// Embed every vector route in one batch call. No embedder (or an empty
/// result) degrades L3 away: vector routes yield nothing. A hard embed
/// failure aborts the recall.
fn embed_vector_routes(
    routes: &[ResolvedSearchPlanRoute],
    embedder: Option<&dyn fluent_llm::embeddings::EmbeddingProvider>,
) -> Result<HashMap<String, Vec<f32>>, RecallError> {
    let vector_routes: Vec<&ResolvedSearchPlanRoute> = routes
        .iter()
        .filter(|route| route.mode == SearchPlanRouteMode::Vector)
        .collect();
    if vector_routes.is_empty() {
        return Ok(HashMap::new());
    }
    let Some(embedder) = embedder else {
        return Ok(HashMap::new());
    };
    let queries: Vec<&str> = vector_routes
        .iter()
        .map(|route| route.query.as_str())
        .collect();
    let batch = embedder
        .embed_batch(&queries)
        .map_err(|error| RecallError::Embed(error.to_string()))?;
    let mut vectors = HashMap::new();
    for (index, route) in vector_routes.iter().enumerate() {
        if let Some(vector) = batch.try_vector(index) {
            if !vector.is_empty() {
                vectors.insert(route.id.clone(), vector.to_vec());
            }
        }
    }
    Ok(vectors)
}

fn collect_adaptive_recall(
    plan: &ResolvedSearchPlan,
    filter: &StorageFilter,
    vector_by_route: &HashMap<String, Vec<f32>>,
    nlp: Option<&spacy_rs::pipeline::NlpPipeline>,
    limit: usize,
    storage: &dyn RecallStorage,
    candidates: &mut HashMap<String, RecallCandidate>,
    policy: RecallPolicy,
) -> Result<usize, RecallError> {
    // M5: fan-out, not a first-accept walk — every route contributes hits
    // each depth (results merge for fusion). The ladder combinator
    // (first-Ok-wins) would drop recalls. Stays.
    let routes = build_recall_routes(plan, filter, nlp, policy);
    let target = recall_target_candidate_count(limit);
    let mut previous_depth = 0;
    let mut depth = RECALL_INITIAL_DEPTH;
    loop {
        let mut saturated = false;
        for route in &routes {
            let hits = recall_route_hits(route, vector_by_route, depth, storage)?;
            // Shadow observations never perturb the deterministic loop:
            // saturation and fusion see exactly the pre-summary behavior.
            let shadow_only =
                route.mode == RecallPath::Summary && policy.summary == SummaryMode::Shadow;
            if shadow_only {
                record_summary_shadow(candidates, &hits);
                continue;
            }
            saturated = saturated || hits.len() >= depth;
            add_recall_hits(candidates, &hits, route, storage, previous_depth)?;
        }
        if candidates.len() >= target || !saturated || depth >= RECALL_MAX_DEPTH {
            return Ok(depth);
        }
        previous_depth = depth;
        depth = (depth * RECALL_GROWTH_FACTOR).min(RECALL_MAX_DEPTH);
    }
}

/// Log summary-route agreement against the deterministic candidates without
/// fusing: which summary hits the deterministic path already finds, and
/// which it would add.
fn record_summary_shadow(candidates: &HashMap<String, RecallCandidate>, hits: &[StorageHit]) {
    use std::collections::HashSet;
    let authoritative: HashSet<&str> = candidates.keys().map(String::as_str).collect();
    let summary: Vec<String> = hits
        .iter()
        .map(|hit| public_entity_id(&hit.fragment).to_string())
        .collect();
    let record = crate::query::shadow::summary_route_shadow(
        &authoritative,
        &summary.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    tracing::info!(
        target: "summary_shadow",
        point = record.point.as_str(),
        label = record.label.as_str(),
        confidence = record.confidence,
        would_have_acted = record.would_have_acted,
        "summary route shadow agreement",
    );
}

/// One labelled retrieval case for summary-index calibration: the queries
/// a summary route must answer plus the controls that must never fire it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct SummaryRecallCase {
    /// Query text.
    pub query: String,
    /// Fragment ids the summary route must return.
    #[serde(default)]
    pub expected: Vec<String>,
    /// Control queries must yield no summary hits.
    #[serde(default)]
    pub control: bool,
    /// Why this case exists.
    #[serde(default)]
    pub reason: String,
}

/// Task-value report for one summary-index measurement: precision/recall
/// over expected hits, false-positive rate over controls.
#[derive(Debug, Clone, PartialEq)]
pub struct SummaryRecallReport {
    /// Hits that matched expectations / all summary hits.
    pub precision: f64,
    /// Expected hits found / all expected hits.
    pub recall: f64,
    /// Controls that fired / all controls.
    pub fpr: f64,
    /// Control queries with any summary hit.
    pub control_fires: usize,
    /// Non-control cases measured.
    pub support: usize,
}

/// Load a summary-index corpus (`summary_index_seed.json` shape).
pub fn load_summary_corpus(path: &std::path::Path) -> Result<Vec<SummaryRecallCase>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("read corpus {}: {e}", path.display()))?;
    let value: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("parse corpus: {e}"))?;
    let point = value.get("point").and_then(|v| v.as_str()).unwrap_or("");
    if point != crate::query::decision_points::SUMMARY_INDEX_POINT {
        return Err(format!("corpus point is {point:?}, want summary_index"));
    }
    let queries = value
        .get("queries")
        .ok_or_else(|| "corpus has no queries".to_string())?;
    serde_json::from_value(queries.clone()).map_err(|e| format!("parse cases: {e}"))
}

/// Measure the summary route against labelled cases: expected fragment ids
/// per query, zero tolerance for control fires. Hermetic: the caller seeds
/// precomputed summary fixtures; no model runs here.
#[must_use]
pub fn measure_summary_recall(
    storage: &dyn RecallStorage,
    cases: &[SummaryRecallCase],
    limit: usize,
) -> SummaryRecallReport {
    use std::collections::HashSet;
    let mut retrieved = 0usize;
    let mut relevant_retrieved = 0usize;
    let mut relevant = 0usize;
    let mut control_fires = 0usize;
    let mut controls = 0usize;
    let mut support = 0usize;
    let filter = StorageFilter::default();
    for case in cases {
        let Ok(hits) = storage.search_summaries(&case.query, limit, &filter) else {
            continue;
        };
        let hit_ids: HashSet<&str> = hits
            .iter()
            .map(|hit| public_entity_id(&hit.fragment))
            .collect();
        if case.control {
            controls += 1;
            if !hit_ids.is_empty() {
                control_fires += 1;
            }
            continue;
        }
        support += 1;
        let expected: HashSet<&str> = case.expected.iter().map(String::as_str).collect();
        relevant_retrieved += hit_ids.intersection(&expected).count();
        retrieved += hit_ids.len();
        relevant += expected.len();
    }
    SummaryRecallReport {
        precision: if retrieved == 0 {
            1.0
        } else {
            relevant_retrieved as f64 / retrieved as f64
        },
        recall: if relevant == 0 {
            1.0
        } else {
            relevant_retrieved as f64 / relevant as f64
        },
        fpr: if controls == 0 {
            0.0
        } else {
            control_fires as f64 / controls as f64
        },
        control_fires,
        support,
    }
}

fn build_recall_routes(
    plan: &ResolvedSearchPlan,
    filter: &StorageFilter,
    nlp: Option<&spacy_rs::pipeline::NlpPipeline>,
    policy: RecallPolicy,
) -> Vec<RecallRoute> {
    let _ = nlp;
    let mut output: Vec<RecallRoute> = plan
        .routes
        .iter()
        .map(|route| RecallRoute {
            id: route.id.clone(),
            mode: route.mode.into(),
            query: route.query.clone(),
            filter: filter.clone(),
            vector_route_id: (route.mode == SearchPlanRouteMode::Vector).then(|| route.id.clone()),
            lemmas: Vec::new(),
        })
        .collect();
    // No lemma discovery route: lemma-only fragments never enter
    // the set (mechanism test pins the non-creation invariant).
    let first_query = plan
        .routes
        .first()
        .map(|route| route.query.clone())
        .unwrap_or_default();
    // Summary route: generated-comment recall over `fragment_summaries`.
    // Computed in both Shadow and Act; fused only in Act.
    if policy.summary != SummaryMode::Disabled && !first_query.trim().is_empty() {
        output.push(RecallRoute {
            id: "summary".to_string(),
            mode: RecallPath::Summary,
            query: first_query,
            filter: filter.clone(),
            vector_route_id: None,
            lemmas: Vec::new(),
        });
    }
    if plan.prefer_symbol != Some(true) {
        return output;
    }
    let mut seen = HashSet::new();
    for route in &plan.routes {
        let symbol_names = crate::query::tokens::symbol_names(&route.query);
        if symbol_names.is_empty() {
            continue;
        }
        let key = format!("{}\0{}", route.id, symbol_names.join("\0"));
        if !seen.insert(key) {
            continue;
        }
        let mut symbol_filter = filter.clone();
        symbol_filter.symbol_names = symbol_names;
        output.push(RecallRoute {
            id: format!("{}.prefer-symbol", route.id),
            mode: RecallPath::Fts,
            query: route.query.clone(),
            filter: symbol_filter,
            vector_route_id: None,
            lemmas: Vec::new(),
        });
    }
    output
}

fn recall_route_hits(
    route: &RecallRoute,
    vector_by_route: &HashMap<String, Vec<f32>>,
    depth: usize,
    storage: &dyn RecallStorage,
) -> Result<Vec<StorageHit>, RecallError> {
    match route.mode {
        RecallPath::Fts => {
            let _phase = crate::profile::Phase::new("recall.route_fts");
            storage.search_fts(&route.query, depth, &route.filter)
        }
        RecallPath::Vector => {
            let _phase = crate::profile::Phase::new("recall.route_vector");
            let route_id = route.vector_route_id.as_deref().unwrap_or(&route.id);
            match vector_by_route.get(route_id) {
                Some(vector) => storage.search_vector(vector, depth, &route.filter),
                None => Ok(Vec::new()),
            }
        }
        RecallPath::Lemma => {
            let _phase = crate::profile::Phase::new("recall.route_lemma");
            if route.lemmas.is_empty() {
                return Ok(Vec::new());
            }
            storage.search_lemmas(&route.lemmas, depth, &route.filter)
        }
        RecallPath::Summary => {
            let _phase = crate::profile::Phase::new("recall.route_summary");
            storage.search_summaries(&route.query, depth, &route.filter)
        }
        RecallPath::Graph => {
            let _phase = crate::profile::Phase::new("recall.route_graph");
            storage.search_callers(&route.query, depth, &route.filter)
        }
        RecallPath::Phrase => {
            // Phrase discovery runs as its own rung, never as a
            // route: this arm is unreachable by construction.
            Ok(Vec::new())
        }
    }
}

fn add_recall_hits(
    candidates: &mut HashMap<String, RecallCandidate>,
    hits: &[StorageHit],
    route: &RecallRoute,
    storage: &dyn RecallStorage,
    previous_depth: usize,
) -> Result<(), RecallError> {
    for (index, hit) in hits.iter().enumerate().skip(previous_depth) {
        let rank = index + 1;
        let entity_id = public_entity_id(&hit.fragment).to_string();
        if !candidates.contains_key(&entity_id) {
            let Some((entity, file)) = resolve_hit_entity(hit, &entity_id, storage)? else {
                continue;
            };
            candidates.insert(
                entity_id.clone(),
                RecallCandidate {
                    id: entity_id.clone(),
                    entity,
                    file,
                    sources: Vec::new(),
                    recall: Vec::new(),
                    evidence: Vec::new(),
                    score: RrfScore::new(0.0),
                    rank: 0,
                    forced: false,
                },
            );
        }
        let candidate = candidates.get_mut(&entity_id).expect("just inserted");
        if !candidate.sources.contains(&route.mode) {
            candidate.sources.push(route.mode);
        }
        candidate.evidence.push(RecallEvidence {
            fragment: hit.fragment.clone(),
            path: route.mode,
            route_id: route.id.clone(),
            query: route.query.clone(),
            rank: Some(rank),
            score: Some(hit.score),
            forced: None,
        });
        add_or_update_recall(candidate, found_trace(route, rank, hit.score));
    }
    Ok(())
}

fn resolve_hit_entity(
    hit: &StorageHit,
    entity_id: &str,
    storage: &dyn RecallStorage,
) -> Result<Option<(Entity, FileInfo)>, RecallError> {
    if hit
        .fragment
        .group
        .as_deref()
        .is_some_and(|group| !group.is_empty())
        && hit.fragment.id != entity_id
    {
        return storage.get_entity(entity_id);
    }
    Ok(Some((fragment_to_entity(&hit.fragment), hit.file.clone())))
}

fn fragment_to_entity(fragment: &EntityFragment) -> Entity {
    Entity {
        id: public_entity_id(fragment).to_string(),
        file_id: fragment.file_id.clone(),
        range: fragment.range.clone(),
        content: fragment.content.clone(),
        metadata: fragment.metadata.clone(),
    }
}

fn found_trace(route: &RecallRoute, rank: usize, score: f64) -> SearchRecallTrace {
    SearchRecallTrace {
        path: route.mode,
        route_id: Some(route.id.clone()),
        query: Some(route.query.clone()),
        found: true,
        forced: None,
        rank: Some(rank),
        score: Some(score),
        reason: None,
    }
}

fn add_or_update_recall(candidate: &mut RecallCandidate, recall: SearchRecallTrace) {
    let Some(existing) = candidate
        .recall
        .iter_mut()
        .find(|item| item.path == recall.path && item.route_id == recall.route_id)
    else {
        candidate.recall.push(recall);
        return;
    };
    if !recall.found {
        return;
    }
    let replace = !existing.found
        || existing.rank.is_none()
        || recall.rank.is_some_and(|rank| Some(rank) < existing.rank);
    if replace {
        let forced = existing.forced == Some(true) || recall.forced == Some(true);
        *existing = recall;
        existing.forced = forced.then_some(true);
        return;
    }
    if recall.forced == Some(true) {
        existing.forced = Some(true);
    }
}

#[allow(clippy::too_many_arguments)]
fn force_track_entity(
    entity_id: &str,
    routes: &[ResolvedSearchPlanRoute],
    vector_by_route: &HashMap<String, Vec<f32>>,
    recall_depth: usize,
    filter: &StorageFilter,
    storage: &dyn RecallStorage,
    candidates: &mut HashMap<String, RecallCandidate>,
) -> Result<(), RecallError> {
    let Some((entity, file)) = storage.get_entity(entity_id)? else {
        return Ok(());
    };
    candidates
        .entry(entity_id.to_string())
        .or_insert_with(|| RecallCandidate {
            id: entity_id.to_string(),
            entity: entity.clone(),
            file: file.clone(),
            sources: Vec::new(),
            recall: Vec::new(),
            evidence: Vec::new(),
            score: RrfScore::new(0.0),
            rank: 0,
            forced: false,
        });
    let seen: HashSet<Option<String>> = candidates[entity_id]
        .recall
        .iter()
        .map(|trace| trace.route_id.clone())
        .collect();
    for route in routes {
        if seen.contains(&Some(route.id.clone())) {
            continue;
        }
        let candidate = candidates.get_mut(entity_id).expect("just inserted");
        if filter_matches_no_files(filter) {
            push_miss(candidate, route, "No files matched the path filters");
            continue;
        }
        if filter
            .file_ids
            .as_ref()
            .is_some_and(|ids| !ids.contains(&file.id))
        {
            push_miss(
                candidate,
                route,
                "Target entity file was excluded by the path filters",
            );
            continue;
        }
        match route.mode {
            SearchPlanRouteMode::Fts => {
                let mut targeted = filter.clone();
                targeted.file_ids = Some(vec![file.id.clone()]);
                targeted.group_ids = vec![entity_id.to_string()];
                let hits = storage.search_fts(&route.query, recall_depth, &targeted)?;
                match hits
                    .iter()
                    .find(|hit| public_entity_id(&hit.fragment) == entity_id)
                {
                    Some(hit) => {
                        push_found(candidate, route, recall_depth + 1, hit.score, &hit.fragment);
                    }
                    None => push_miss(
                        candidate,
                        route,
                        "Target entity did not match the FTS query",
                    ),
                }
            }
            SearchPlanRouteMode::Vector => {
                let Some(vector) = vector_by_route.get(&route.id) else {
                    push_miss(
                        candidate,
                        route,
                        "Vector route was not available for this query",
                    );
                    continue;
                };
                let mut targeted = filter.clone();
                targeted.file_ids = Some(vec![file.id.clone()]);
                targeted.group_ids = vec![entity_id.to_string()];
                let hits = storage.search_vector(vector, recall_depth, &targeted)?;
                match hits
                    .iter()
                    .find(|hit| public_entity_id(&hit.fragment) == entity_id)
                {
                    Some(hit) => {
                        push_found(candidate, route, recall_depth + 1, hit.score, &hit.fragment);
                    }
                    None => push_miss(
                        candidate,
                        route,
                        "Target entity could not be scored by vector search",
                    ),
                }
            }
            SearchPlanRouteMode::Graph => {
                let mut targeted = filter.clone();
                targeted.file_ids = Some(vec![file.id.clone()]);
                targeted.group_ids = vec![entity_id.to_string()];
                let hits = storage.search_callers(&route.query, recall_depth, &targeted)?;
                match hits
                    .iter()
                    .find(|hit| public_entity_id(&hit.fragment) == entity_id)
                {
                    Some(hit) => {
                        push_found(candidate, route, recall_depth + 1, hit.score, &hit.fragment);
                    }
                    None => push_miss(
                        candidate,
                        route,
                        "Target entity did not match the graph query",
                    ),
                }
            }
        }
    }
    Ok(())
}

fn push_miss(candidate: &mut RecallCandidate, route: &ResolvedSearchPlanRoute, reason: &str) {
    candidate.recall.push(SearchRecallTrace {
        path: route.mode.into(),
        route_id: Some(route.id.clone()),
        query: Some(route.query.clone()),
        found: false,
        forced: Some(true),
        rank: None,
        score: None,
        reason: Some(reason.to_string()),
    });
}

fn push_found(
    candidate: &mut RecallCandidate,
    route: &ResolvedSearchPlanRoute,
    rank: usize,
    score: f64,
    fragment: &EntityFragment,
) {
    if !candidate.sources.contains(&route.mode.into()) {
        candidate.sources.push(route.mode.into());
    }
    candidate.evidence.push(RecallEvidence {
        fragment: fragment.clone(),
        path: route.mode.into(),
        route_id: route.id.clone(),
        query: route.query.clone(),
        rank: Some(rank),
        score: Some(score),
        forced: Some(true),
    });
    add_or_update_recall(
        candidate,
        SearchRecallTrace {
            path: route.mode.into(),
            route_id: Some(route.id.clone()),
            query: Some(route.query.clone()),
            found: true,
            forced: Some(true),
            rank: Some(rank),
            score: Some(score),
            reason: None,
        },
    );
}

#[cfg(test)]
#[path = "../../tests/query_recall.rs"]
mod tests;

#[cfg(test)]
#[path = "../../tests/query_ladder.rs"]
mod ladder_tests;

#[cfg(test)]
#[path = "../../tests/query_vector_lift.rs"]
mod vector_lift_tests;

#[cfg(test)]
#[path = "../../tests/recall_tie_break.rs"]
mod tie_break_tests;

#[cfg(test)]
#[path = "../../tests/tie_break_calibration.rs"]
mod tie_break_calibration_tests;
// touch
