//! Relevance gate ahead of fusion: task-value grounding plus producer
//! self-doubt, measured on separate axes.
//!
//! A fused hit must name the query subject (task-value: how many
//! significant query terms its content mentions) and, when it rides the
//! vector rung alone, must sit near the query's best vector evidence
//! (producer self-doubt: margin below the best score of the same query,
//! never an absolute cross-corpus floor — absolute BM25/cosine floors do
//! not transfer across corpora, so this gate deliberately has none).
//! Absolute-score floors are a confidence number standing in for a
//! correctness judgment; the margin below best is still confidence, but
//! it is self-normalized per query and only ever narrows, while the
//! term-match count is the task-value axis that decides grounding.
//!
//! The default gate keeps everything (byte-identical recall until a
//! calibration entry promotes measured values). Forced (tracked)
//! candidates are exempt, and a gate that would drop every candidate
//! drops none unless the caller opts into strictness
//! (`fail_open: false`), which returns the empty set as an abstain.

use std::collections::{HashMap, HashSet};

use crate::query::fusion::RecallCandidate;
use crate::search_types::RecallPath;

/// Gate thresholds for one recall. Keep-all default: recall behaves
/// byte-identically until calibration promotes measured values.
/// `fail_open` is the abstain doctrine switch: true keeps a set that
/// would otherwise empty (a converged index never answers empty from
/// gating alone); false lets an all-junk set empty so the caller can
/// answer "no confident match" honestly. Default true — strictness
/// is always an explicit opt-in per call site.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RecallGate {
    /// Minimum significant query terms a hit's content must mention.
    /// Zero keeps everything on this axis.
    pub min_matched_terms: usize,
    /// Vector-only hits scoring further than this below the query's
    /// best vector evidence drop. `1.0` or more keeps everything
    /// (similarities live in `[0, 1]`).
    pub vector_margin: f64,
    /// False lets an all-dropped set empty (abstain path).
    pub fail_open: bool,
}

impl Default for RecallGate {
    fn default() -> Self {
        Self {
            min_matched_terms: 0,
            vector_margin: 1.0,
            fail_open: true,
        }
    }
}

impl RecallGate {
    /// True when no candidate can drop on either axis.
    #[must_use]
    pub fn is_keep_all(self) -> bool {
        self.min_matched_terms == 0 && self.vector_margin >= 1.0
    }
}

/// Scaled term floor for a query length: half the terms, clamped to
/// `[1, 3]`. Empty queries floor at zero (nothing asked, nothing
/// filtered). Helper for calibration callers; the gate itself stores
/// the resolved value.
#[must_use]
pub fn scaled_min_terms(query_term_count: usize) -> usize {
    if query_term_count == 0 {
        return 0;
    }
    (query_term_count / 2).clamp(1, 3)
}

/// Outcome of one gate pass, for logs and calibration reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GateReport {
    /// Candidates kept.
    pub kept: usize,
    /// Candidates dropped.
    pub dropped: usize,
}

/// How many significant query terms one candidate's content mentions.
/// Token-set intersection with camelCase sub-tokens, never substring:
/// grounding is task-value (does the evidence name the subject).
fn candidate_tokens(candidate: &RecallCandidate) -> std::collections::HashSet<String> {
    let mut texts = Vec::new();
    match &candidate.entity.content {
        crate::search_types::FragmentContent::Text { text } => texts.push(text.clone()),
        crate::search_types::FragmentContent::Image { .. } => {}
    }
    // Recall matches these metadata fields lexically; the grounding
    // axis must see the same evidence, or doc/signature-grounded hits
    // read as ungrounded and a strict gate wrongly abstains.
    match &candidate.entity.metadata {
        Some(crate::search_types::EntityMetadata::Code {
            symbol_name,
            scope,
            signature,
            doc,
            ..
        }) => {
            texts.extend(symbol_name.iter().cloned());
            texts.extend(scope.iter().cloned());
            texts.extend(signature.iter().cloned());
            texts.extend(doc.iter().cloned());
        }
        Some(crate::search_types::EntityMetadata::Markdown { heading, scope, .. }) => {
            texts.extend(heading.iter().cloned());
            texts.extend(scope.iter().cloned());
        }
        None => {}
    }
    let mut out = std::collections::HashSet::new();
    for raw in &texts {
        out.extend(crate::query::tokens::tokens_with_camel_subtokens(raw));
    }
    out
}

/// How many significant query terms one candidate's content mentions.
/// Token-set intersection with camelCase sub-tokens, never substring:
/// grounding is task-value (does the evidence name the subject).
/// Metadata counts alongside body text: the lexical route matches
/// symbol names, signatures, doc comments, and headings, so a hit
/// grounded only through those fields (e.g. "adds" via a doc comment)
/// is grounded, not junk.
#[must_use]
pub fn matched_term_count(candidate: &RecallCandidate, query_terms: &[String]) -> usize {
    if query_terms.is_empty() {
        return 0;
    }
    let tokens = candidate_tokens(candidate);
    query_terms
        .iter()
        .filter(|term| tokens.contains(term.as_str()))
        .count()
}

/// Best finite vector evidence score across all candidates, when any
/// vector evidence carries one. Non-finite scores read as absent:
/// self-doubt must be a number before it narrows anything.
fn best_vector_score<S: ::std::hash::BuildHasher>(
    candidates: &HashMap<String, RecallCandidate, S>,
) -> Option<f64> {
    candidates
        .values()
        .flat_map(|candidate| candidate.evidence.iter())
        .filter(|evidence| evidence.path == RecallPath::Vector)
        .filter_map(|evidence| evidence.score)
        .filter(|score| score.is_finite())
        .fold(None, |best: Option<f64>, score| {
            Some(best.map_or(score, |top| top.max(score)))
        })
}

/// Drop ungated candidates before fusion. Forced candidates are exempt;
/// a gate that would drop everything drops nothing.
pub fn apply_recall_gate<S: ::std::hash::BuildHasher>(
    candidates: &mut HashMap<String, RecallCandidate, S>,
    query_terms: &[String],
    gate: &RecallGate,
) -> GateReport {
    if gate.is_keep_all() || candidates.is_empty() || query_terms.is_empty() {
        return GateReport {
            kept: candidates.len(),
            dropped: 0,
        };
    }
    let best = best_vector_score(candidates);
    let mut drop: HashSet<String> = HashSet::new();
    for (id, candidate) in candidates.iter() {
        if candidate.forced {
            continue;
        }
        if matched_term_count(candidate, query_terms) < gate.min_matched_terms {
            drop.insert(id.clone());
            continue;
        }
        let vector_only =
            candidate.sources.len() == 1 && candidate.sources.contains(&RecallPath::Vector);
        if vector_only {
            let score = candidate
                .evidence
                .iter()
                .filter(|evidence| evidence.path == RecallPath::Vector)
                .filter_map(|evidence| evidence.score)
                .filter(|score| score.is_finite())
                .fold(None, |top: Option<f64>, score| {
                    Some(top.map_or(score, |best| best.max(score)))
                });
            if let (Some(score), Some(top)) = (score, best) {
                if score < top - gate.vector_margin {
                    drop.insert(id.clone());
                }
            }
        }
    }
    // Fail-open (doctrine default): gating never empties a non-empty
    // candidate set. Strict callers opt out per call site and take
    // the empty set as an honest abstain.
    if !drop.is_empty() && drop.len() >= candidates.len() {
        if gate.fail_open {
            return GateReport {
                kept: candidates.len(),
                dropped: 0,
            };
        }
        candidates.clear();
        return GateReport {
            kept: 0,
            dropped: drop.len(),
        };
    }
    for id in &drop {
        candidates.remove(id);
    }
    GateReport {
        kept: candidates.len(),
        dropped: drop.len(),
    }
}

#[cfg(test)]
#[path = "../../tests/query_gate.rs"]
mod tests;
