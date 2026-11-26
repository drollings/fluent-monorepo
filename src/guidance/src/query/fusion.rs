//! Candidate fusion: score sums, ordering, evidence sort, limit/track cut,
//! and hit materialization. Ports zvec `fuseCandidates`, `sortEvidence`,
//! `candidateToHit`, `candidateToTrace`, and the visible/track slice.
//!
//! Scoring runs through the single generalized kernel
//! (`search_vector::math::rrf_merge_n`) with zvec 1-based storage ranks.
//!
//! Score stance — read before touching this module: the fused score is an
//! ordinal composite over incommensurable within-route orders, not a
//! confidence. Each route ranks by its own private scale (unbounded BM25
//! magnitudes on FTS, constant weights on the lemma route, embedding
//! distances on the vector route); the kernel sums `1/(K + rank)` terms and
//! therefore compares positions, never magnitudes. Consequences:
//!
//! - A single top-rank hit does not outvote two mid-rank hits. With three
//!   routes, `[Fts#1]` scores `1/61` while `[Lemma#5, Vector#5]` scores
//!   `2/65` — the diffuse candidate fuses first. Precise-hit-wins is not
//!   guaranteed; the boundary pin below (`…_two_mid_ranks_outvote_one_top_rank`)
//!   asserts the exact arithmetic.
//! - No consumer may read fused scores as magnitudes: display rounding is
//!   lossy, cross-route score arithmetic is unsound (constant lemma weights
//!   alone prove the scales do not commute), and rank ties break
//!   lexicographically by id.
//! - Adding a scoring route re-opens this stance. A fourth route changes
//!   every composite sum, so it ships only with a blast-radius re-meter
//!   over the full quality matrix — never as a silent kernel tweak.

use std::collections::HashMap;
use std::time::Instant;

use crate::search_constants::RRF_K;
use crate::search_types::{
    derive_matched_by, public_entity_id, Entity, FileInfo, RecallPath, RrfScore, SearchFinalTrace,
    SearchHit, SearchHitEvidence, SearchHitTrace, SearchRecallTrace, SearchStageTrace,
};

/// One recall evidence: the fragment plus where it surfaced.
#[derive(Debug, Clone)]
pub struct RecallEvidence {
    /// Hit fragment.
    pub fragment: crate::search_types::EntityFragment,
    /// Recall path.
    pub path: RecallPath,
    /// Route id.
    pub route_id: String,
    /// Route query.
    pub query: String,
    /// 1-based recall rank.
    pub rank: Option<usize>,
    /// Raw recall score.
    pub score: Option<f64>,
    /// Force-append flag (set on force-tracked evidence).
    pub forced: Option<bool>,
}

/// A fused candidate under construction.
#[derive(Debug, Clone)]
pub struct RecallCandidate {
    /// Public entity id.
    pub id: String,
    /// Resolved entity.
    pub entity: Entity,
    /// Owning file.
    pub file: FileInfo,
    /// Contributing paths (deduped).
    pub sources: Vec<RecallPath>,
    /// Per-route recall traces.
    pub recall: Vec<SearchRecallTrace>,
    /// Rank-ordered evidence (sorted at materialization).
    pub evidence: Vec<RecallEvidence>,
    /// Fused RRF score (ordinal composite — see [`crate::search_types::RrfScore`]).
    pub score: crate::search_types::RrfScore,
    /// 1-based fused rank (0 until fused).
    pub rank: usize,
    /// Force-append flag.
    pub forced: bool,
}

/// Bounded scope rank prior: findings whose crate matches the
/// hypothesis gain a small score boost (reorder only, never a filter —
/// the unscoped pool is always retained as the recall safety net).
/// Deterministic fallback when unavailable: funnel terms only, labelled.
#[must_use]
pub fn apply_scope_prior(
    mut candidates: Vec<RecallCandidate>,
    scope_crate: Option<&str>,
) -> Vec<RecallCandidate> {
    const PRIOR_BOOST: f64 = 0.05;
    if let Some(want) = scope_crate {
        for candidate in &mut candidates {
            let gate = crate::component_map::component_gate_for_path(&candidate.file.relative_path);
            if gate.package == want {
                let boosted = candidate.score.0 + PRIOR_BOOST;
                candidate.score = RrfScore::new(boosted);
            }
        }
        common_core::score::sort_by_score_desc(
            &mut candidates,
            |candidate| candidate.score.0,
            |a, b| a.id.cmp(&b.id),
        );
        for (index, candidate) in candidates.iter_mut().enumerate() {
            candidate.rank = index + 1;
        }
    }
    candidates
}
/// Scaled scope prior: multiplicative 5% nudge preserving RRF order.
/// Fixes the flat `+0.05` blast radius (§2.2.4): at `K=60` a single #1
/// hit scores `1/61 ≈ 0.0164`, so a flat boost outvotes a second route.
/// Multiplying keeps the prior tiebreak-scale — near-ties reorder,
/// multi-route evidence still wins. Same reorder-only, never-filter.
#[must_use]
pub fn apply_scope_prior_scaled(
    mut candidates: Vec<RecallCandidate>,
    scope_crate: Option<&str>,
) -> Vec<RecallCandidate> {
    const PRIOR_SCALE: f64 = 1.05;
    if let Some(want) = scope_crate {
        for candidate in &mut candidates {
            let gate = crate::component_map::component_gate_for_path(&candidate.file.relative_path);
            if gate.package == want {
                candidate.score = RrfScore::new(candidate.score.0 * PRIOR_SCALE);
            }
        }
        common_core::score::sort_by_score_desc(
            &mut candidates,
            |candidate| candidate.score.0,
            |a, b| a.id.cmp(&b.id),
        );
        for (index, candidate) in candidates.iter_mut().enumerate() {
            candidate.rank = index + 1;
        }
    }
    candidates
}
/// Graph-vote weight: on caller-seeking plans (the plan fires the graph
/// route) a graph posting counts double. Mechanism: the graph route
/// answers the question asked (caller evidence), while lexical routes
/// are vocabulary fallbacks — so caller evidence weighs as two
/// independent witnesses. Per-term re-scoring from the traces (not a
/// composite scale — lexical terms keep weight 1.0), then the same
/// re-sort + re-rank as the scope prior. `has_graph_route = false`
/// returns the input untouched (blast radius is caller-seeking
/// queries by construction). Weight 2.0 is the smallest integer that
/// promotes a graph#1-backed candidate over a 3-route lexical
/// consensus (rel-003 arithmetic); revisit with learned weights once
/// the >=50-label audit battery lands.
#[must_use]
pub fn apply_graph_vote_weight(
    mut candidates: Vec<RecallCandidate>,
    has_graph_route: bool,
) -> Vec<RecallCandidate> {
    const GRAPH_VOTE_WEIGHT: f64 = 2.0;
    if !has_graph_route {
        return candidates;
    }
    for candidate in &mut candidates {
        let backed = candidate.recall.iter().any(|trace| {
            trace.found
                && trace.rank.is_some()
                && trace.path == crate::search_types::RecallPath::Graph
        });
        if !backed {
            continue;
        }
        let mut weighted = 0.0;
        for trace in &candidate.recall {
            if !trace.found {
                continue;
            }
            let Some(rank) = trace.rank else { continue };
            // Mirror the kernel's floor: a deep vector vote already
            // trimmed from the composite stays trimmed here.
            let has_lexical = candidate
                .recall
                .iter()
                .any(|other| other.found && other.path != crate::search_types::RecallPath::Vector);
            if trace.path == crate::search_types::RecallPath::Vector
                && rank > crate::search_constants::VECTOR_RANK_FLOOR
                && has_lexical
            {
                continue;
            }
            let weight = if trace.path == crate::search_types::RecallPath::Graph {
                GRAPH_VOTE_WEIGHT
            } else {
                1.0
            };
            weighted += weight / (crate::search_constants::RRF_K + rank as f64);
        }
        candidate.score = RrfScore::new(weighted);
    }
    common_core::score::sort_by_score_desc(
        &mut candidates,
        |candidate| candidate.score.0,
        |a, b| a.id.cmp(&b.id),
    );
    for (index, candidate) in candidates.iter_mut().enumerate() {
        candidate.rank = index + 1;
    }
    candidates
}
/// Scoring composes the shared seam
/// (`crate::query::rrf::score_postings` — the one kernel-call site);/// the trace filtering, composite wrap, and rank assignment stay here
/// (domain logic, not math).
/// Score, order, and rank candidates: `score = Σ 1/(K + rank)` over found
/// recalls, lexicographic id tie-break. Source: `fuseCandidates`.
/// Scoring composes the shared seam
/// (`crate::query::rrf::score_postings` — the one kernel-call site);/// the trace filtering, composite wrap, and rank assignment stay here
/// (domain logic, not math).
#[must_use]
pub fn fuse_candidates(mut candidates: Vec<RecallCandidate>) -> Vec<RecallCandidate> {
    let postings: Vec<(String, usize)> = candidates
        .iter()
        .flat_map(|candidate| {
            // Deep-vector floor (H-7): a bottom-quartile vector vote must
            // not outvote lexical consensus — but it stays the deciding
            // vote when the candidate has nothing else (conceptual
            // queries keep every posting; fail-open like the gate).
            let has_lexical = candidate
                .recall
                .iter()
                .any(|trace| trace.found && trace.path != crate::search_types::RecallPath::Vector);
            candidate
                .recall
                .iter()
                .filter(|trace| trace.found && trace.rank.is_some())
                .filter(move |trace| {
                    let rank = trace.rank.unwrap_or(usize::MAX);
                    trace.path != crate::search_types::RecallPath::Vector
                        || rank <= crate::search_constants::VECTOR_RANK_FLOOR
                        || !has_lexical
                })
                .map(|trace| (candidate.id.clone(), trace.rank.unwrap_or(usize::MAX)))
        })
        .collect();
    let scores: HashMap<String, f64> = crate::query::rrf::score_postings(postings, RRF_K);
    for candidate in &mut candidates {
        // The single sanctioned composite wrap: kernel output in,
        // ordinal out. Nothing else in the tree constructs this type
        // from a magnitude except explicit test fixtures.
        candidate.score = RrfScore::new(scores.get(&candidate.id).copied().unwrap_or(0.0));
        candidate.forced = candidate
            .recall
            .iter()
            .any(|trace| trace.forced == Some(true));
    }
    common_core::score::sort_by_score_desc(
        &mut candidates,
        |candidate| candidate.score.0,
        |a, b| a.id.cmp(&b.id),
    );
    for (index, candidate) in candidates.iter_mut().enumerate() {
        candidate.rank = index + 1;
    }
    candidates
}

/// Sort evidence by rank (missing last), path (`fts` < `vector`), fragment
/// id. Source: `sortEvidence`. The key order lives in `evidence_order`
/// (single source of truth); owned call sites compose it with
/// `common_core::sort::sorted_by_vec`, this slice form keeps the in-place
/// spelling for borrowed data.
pub fn sort_evidence(evidence: &mut [RecallEvidence]) {
    evidence.sort_by(evidence_order);
}

/// Evidence ordering key: rank, then route path, then fragment id.
/// Shared by [`sort_evidence`] and the owned `build_hit` path so the
/// tiebreak order cannot drift between the two spellings.
fn evidence_order(left: &RecallEvidence, right: &RecallEvidence) -> std::cmp::Ordering {
    left.rank
        .unwrap_or(usize::MAX)
        .cmp(&right.rank.unwrap_or(usize::MAX))
        .then_with(|| path_order(left.path).cmp(&path_order(right.path)))
        .then_with(|| left.fragment.id.cmp(&right.fragment.id))
}

fn path_order(path: RecallPath) -> u8 {
    match path {
        RecallPath::Fts => 0,
        RecallPath::Vector => 1,
        RecallPath::Lemma => 2,
        RecallPath::Summary => 3,
        RecallPath::Graph => 4,
        RecallPath::Phrase => 5,
    }
}

/// File-diversity cap: keep the best-ranked rows per file,
/// backfill from deeper ranks so the count stays stable. Input is
/// fused rank order (best first); output preserves it. Forced rows
/// are exempt so force-track survives the cap. This is the
/// score-ordered counterpart to the read-plane excerpt union in
/// `read::evidence::EvidenceSet` (unioning text is wrong here:
/// recall must keep rank order plus a stable count, never merge
/// excerpts), so it lives beside fusion, not behind that helper.
#[must_use]
pub fn cap_files_keep_best(
    candidates: Vec<RecallCandidate>,
    per_file: usize,
) -> Vec<RecallCandidate> {
    let per_file = per_file.max(1);
    let mut seen: HashMap<String, usize> = HashMap::new();
    candidates
        .into_iter()
        .filter(|candidate| {
            if candidate.forced {
                return true;
            }
            let count = seen.entry(candidate.file.id.clone()).or_insert(0);
            *count += 1;
            *count <= per_file
        })
        .collect()
}

/// Final cut: first `limit` fused candidates plus the force-tracked one when
/// it fell outside. Source: the visible/track slice.
#[must_use]
pub fn apply_limit_and_track(
    mut ordered: Vec<RecallCandidate>,
    limit: usize,
    track_entity_id: Option<&str>,
) -> Vec<RecallCandidate> {
    let mut visible: Vec<RecallCandidate> = ordered.drain(..limit.min(ordered.len())).collect();
    if let Some(tracked) = track_entity_id {
        if !visible.iter().any(|candidate| candidate.id == tracked) {
            if let Some(position) = ordered.iter().position(|candidate| candidate.id == tracked) {
                visible.push(ordered.remove(position));
            }
        }
    }
    visible
}

/// Per-hit trace: recall + fusion position + final cut.
/// Source: `candidateToTrace` (`returnedByLimit = rank <= limit`).
#[must_use]
pub fn candidate_trace(candidate: &RecallCandidate, limit: usize) -> SearchHitTrace {
    SearchHitTrace {
        recall: candidate.recall.clone(),
        fusion: Some(SearchStageTrace {
            rank: candidate.rank,
            score: candidate.score,
            forced: candidate.forced.then_some(true),
        }),
        ranking: None,
        final_trace: SearchFinalTrace {
            returned_by_limit: candidate.rank <= limit,
            cutoff_rank: limit,
        },
    }
}

/// Materialize a candidate into a search hit (evidence sorted, provenance
/// derived). Source: `candidateToHit`.
#[must_use]
pub fn build_hit(candidate: &RecallCandidate, limit: usize, trace: bool) -> SearchHit {
    let evidence = common_core::sort::sorted_by_vec(candidate.evidence.clone(), evidence_order);
    SearchHit {
        entity: candidate.entity.clone(),
        file: candidate.file.clone(),
        evidence: evidence
            .into_iter()
            .map(|item| SearchHitEvidence {
                range: item.fragment.range.clone(),
                content: item.fragment.content.clone(),
                metadata: item.fragment.metadata.clone(),
                is_entity: item.fragment.id == public_entity_id(&item.fragment),
                path: item.path,
                route_id: Some(item.route_id),
                query: Some(item.query),
                rank: item.rank,
                score: item.score,
                forced: item.forced,
            })
            .collect(),
        rank: candidate.rank,
        score: candidate.score,
        matched_by: derive_matched_by(&candidate.sources),
        trace: trace.then(|| candidate_trace(candidate, limit)),
    }
}

/// Stage-timing collector: `record` stamps elapsed-since-previous.
/// Names mirror the zvec `TimingCollector` stages (`search_total`, …).
#[derive(Debug)]
pub struct TimingCollector {
    start: Instant,
    last: Instant,
    entries: Vec<crate::search_types::TimingEntry>,
}

impl TimingCollector {
    /// Start collection.
    #[must_use]
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            start: now,
            last: now,
            entries: Vec::new(),
        }
    }

    /// Stamp `name` with the milliseconds since the previous stamp.
    pub fn record(&mut self, name: &str) {
        let now = Instant::now();
        let elapsed = now.duration_since(self.last).as_secs_f64() * 1000.0;
        self.last = now;
        self.entries.push(crate::search_types::TimingEntry {
            name: name.to_string(),
            duration_ms: elapsed,
            count: None,
        });
    }

    /// Finish with a `search_total` stamp and take the entries.
    #[must_use]
    pub fn finish(mut self) -> Vec<crate::search_types::TimingEntry> {
        let total = self.start.elapsed().as_secs_f64() * 1000.0;
        self.entries.push(crate::search_types::TimingEntry {
            name: "search_total".to_string(),
            duration_ms: total,
            count: None,
        });
        self.entries
    }
}

impl Default for TimingCollector {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "../../tests/query_fusion.rs"]
mod tests;

#[cfg(test)]
#[path = "../../tests/file_cap_calibration.rs"]
mod file_cap_calibration_tests;
// touch
