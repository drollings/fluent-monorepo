//! Staged match pipeline: exact-ID → FTS → semantic → decision.
//!
//! Each stage is bounded, order-preserving, and audited (lengths only,
//! never state bytes). Exact-ID hits behave as before; only miss
//! fallback ordering changes. Semantic here is an offline token-set
//! stand-in; production wires `CachedEmbeddingProvider` behind the same
//! stage boundary with `admit = !degraded`.

use std::collections::{HashMap, HashSet};

use crate::purpose::{MediaKind, PurposeGate};

/// One searchable item (kind-gated before it can place).
#[derive(Debug, Clone)]
pub struct MatchCandidate {
    pub id: String,
    pub text: String,
    pub kind: MediaKind,
}

/// One lookup (kind-gated the same way).
#[derive(Debug, Clone)]
pub struct MatchQuery {
    pub text: String,
    pub kind: MediaKind,
}

/// Which stage produced a hit (provenance, never merged silently).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchStage {
    ExactId,
    Fts,
    Semantic,
    Reranked,
}

/// One placement-ready hit.
#[derive(Debug, Clone)]
pub struct MatchHit {
    pub index: usize,
    pub id: String,
    pub stage: MatchStage,
    pub score: f64,
    /// Task-value flag: degraded proposals are usable once, never stored.
    pub degraded: bool,
    pub cacheable: bool,
}

/// Task-value thresholds for the pipeline (confidence never gates commits).
#[derive(Debug, Clone, Copy)]
pub struct MatchThresholds {
    pub fts_min_overlap: usize,
    pub semantic_top_k: usize,
}

impl Default for MatchThresholds {
    fn default() -> Self {
        Self {
            fts_min_overlap: 1,
            semantic_top_k: 8,
        }
    }
}

fn tokens(text: &str) -> HashSet<String> {
    common_core::string::fts_match_tokens(&crate::anonymize::anonymize(text))
        .into_iter()
        .collect()
}

/// Precomputed per-candidate token sets: build once, intersect per query.
///
/// `tokens()` runs the full 12-regex `anonymize` scan, so calling it per
/// query x per candidate is O(N.M) PII work. `MatchIndex::build` pays that
/// once; the stage functions then do set intersections only.
#[derive(Debug, Clone, Default)]
pub struct MatchIndex {
    token_sets: Vec<HashSet<String>>,
}

impl MatchIndex {
    /// Tokenize every candidate once with the shared `tokens()` function.
    #[must_use]
    pub fn build(candidates: &[MatchCandidate]) -> Self {
        Self {
            token_sets: candidates
                .iter()
                .map(|candidate| tokens(&candidate.text))
                .collect(),
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.token_sets.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.token_sets.is_empty()
    }
}

/// Single home for hit ordering: score desc, then index asc (stable).
fn cmp_hits(left: &MatchHit, right: &MatchHit) -> std::cmp::Ordering {
    right
        .score
        .total_cmp(&left.score)
        .then_with(|| left.index.cmp(&right.index))
}

/// Exact-ID hash join (ID equality; hash home is `common_core::hash`).
pub fn match_exact_id(query: &MatchQuery, candidates: &[MatchCandidate]) -> Vec<MatchHit> {
    let wanted = query.text.trim().to_string();
    let _frame = common_core::hash::blake3_hex(wanted.as_bytes());
    let mut by_id: HashMap<&str, (usize, &MatchCandidate)> = HashMap::new();
    for (index, candidate) in candidates.iter().enumerate() {
        by_id
            .entry(candidate.id.as_str())
            .or_insert((index, candidate));
    }
    by_id
        .get(wanted.as_str())
        .map(|(index, candidate)| {
            vec![MatchHit {
                index: *index,
                id: candidate.id.clone(),
                stage: MatchStage::ExactId,
                score: 1.0,
                degraded: false,
                cacheable: true,
            }]
        })
        .unwrap_or_default()
}

/// FTS token-overlap shortlist (shared `fts_match_tokens` tokenizer).
pub fn match_fts(
    query: &MatchQuery,
    candidates: &[MatchCandidate],
    min_overlap: usize,
) -> Vec<MatchHit> {
    match_fts_with_index(
        query,
        candidates,
        &MatchIndex::build(candidates),
        min_overlap,
    )
}

/// Indexed FTS core: per-candidate sets come from `MatchIndex`, so the
/// query pays one `tokens()` scan and each candidate pays a set
/// intersection — no per-candidate regex work.
pub fn match_fts_with_index(
    query: &MatchQuery,
    candidates: &[MatchCandidate],
    index: &MatchIndex,
    min_overlap: usize,
) -> Vec<MatchHit> {
    let wanted = tokens(&query.text);
    let mut hits = Vec::new();
    for (index_pos, candidate) in candidates.iter().enumerate() {
        let have = index.token_sets.get(index_pos);
        let overlap = match have {
            Some(set) => wanted.intersection(set).count(),
            None => tokens(&candidate.text).intersection(&wanted).count(),
        };
        if overlap >= min_overlap.max(1) {
            hits.push(MatchHit {
                index: index_pos,
                id: candidate.id.clone(),
                stage: MatchStage::Fts,
                score: overlap as f64,
                degraded: false,
                cacheable: true,
            });
        }
    }
    hits.sort_by(cmp_hits);
    hits
}

/// Offline semantic stand-in: Jaccard over FTS tokens (bounded top-k).
/// Production wires `CachedEmbeddingProvider` here with `admit=!degraded`;
/// the stage boundary and ordering contract do not change.
pub fn match_semantic(
    query: &MatchQuery,
    candidates: &[MatchCandidate],
    top_k: usize,
) -> Vec<MatchHit> {
    match_semantic_with_index(query, candidates, &MatchIndex::build(candidates), top_k)
}

/// Indexed semantic core (see `match_fts_with_index` for the cost note).
pub fn match_semantic_with_index(
    query: &MatchQuery,
    candidates: &[MatchCandidate],
    index: &MatchIndex,
    top_k: usize,
) -> Vec<MatchHit> {
    let wanted = tokens(&query.text);
    let mut hits = Vec::new();
    for (index_pos, candidate) in candidates.iter().enumerate() {
        let have_owned;
        let have = if let Some(set) = index.token_sets.get(index_pos) {
            set
        } else {
            have_owned = tokens(&candidate.text);
            &have_owned
        };
        let union = wanted.union(have).count().max(1) as f64;
        let inter = wanted.intersection(have).count() as f64;
        let score = inter / union;
        if score > 0.0 {
            hits.push(MatchHit {
                index: index_pos,
                id: candidate.id.clone(),
                stage: MatchStage::Semantic,
                score,
                degraded: false,
                cacheable: true,
            });
        }
    }
    hits.sort_by(cmp_hits);
    hits.truncate(top_k.max(1));
    hits
}

/// Decision rerank: confidence orders, purpose disposes (reuses the pure
/// `bulk_rerank` order contract; networked `rank_score` is the twin).
pub fn rerank_with_gate(
    hits: Vec<MatchHit>,
    candidates: &[MatchCandidate],
    gate: &PurposeGate,
    node: &MediaKind,
) -> Vec<MatchHit> {
    let mut kept = Vec::new();
    for mut hit in hits {
        let Some(candidate) = candidates.get(hit.index) else {
            continue;
        };
        if !gate.allows(&candidate.kind, node) {
            continue;
        }
        hit.stage = MatchStage::Reranked;
        kept.push(hit);
    }
    kept.sort_by(cmp_hits);
    kept
}

/// Four-stage pipeline (bounded, order-preserving, audited by lengths).
pub fn pipeline(
    query: &MatchQuery,
    candidates: &[MatchCandidate],
    gate: &PurposeGate,
    thresholds: MatchThresholds,
) -> Vec<MatchHit> {
    tracing::debug!(
        query_len = query.text.len(),
        candidates = candidates.len(),
        "match pipeline start"
    );
    let exact = match_exact_id(query, candidates);
    if !exact.is_empty() {
        let gated = rerank_with_gate(exact, candidates, gate, &query.kind);
        tracing::debug!(hits = gated.len(), "match pipeline exact");
        return gated;
    }
    // Build once per pipeline: FTS + semantic share the sets, so a miss at
    // every stage costs one scan per candidate, not one per stage.
    let index = MatchIndex::build(candidates);
    let fts = match_fts_with_index(query, candidates, &index, thresholds.fts_min_overlap);
    if !fts.is_empty() {
        let gated = rerank_with_gate(fts, candidates, gate, &query.kind);
        tracing::debug!(hits = gated.len(), "match pipeline fts");
        return gated;
    }
    let semantic = match_semantic_with_index(query, candidates, &index, thresholds.semantic_top_k);
    let gated = rerank_with_gate(semantic, candidates, gate, &query.kind);
    tracing::debug!(hits = gated.len(), "match pipeline semantic");
    gated
}

#[cfg(test)]
#[path = "../tests/match_pipeline.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/match_calibration.rs"]
mod calibration_tests;
