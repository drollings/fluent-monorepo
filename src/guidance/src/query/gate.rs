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
//! drops none (fail-open: a converged index never answers empty from
//! gating alone).

use std::collections::{HashMap, HashSet};

use crate::query::fusion::RecallCandidate;
use crate::search_types::RecallPath;

/// Gate thresholds for one recall. Keep-all default: recall behaves
/// byte-identically until calibration promotes measured values.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RecallGate {
    /// Minimum significant query terms a hit's content must mention.
    /// Zero keeps everything on this axis.
    pub min_matched_terms: usize,
    /// Vector-only hits scoring further than this below the query's
    /// best vector evidence drop. `1.0` or more keeps everything
    /// (similarities live in `[0, 1]`).
    pub vector_margin: f64,
}

impl Default for RecallGate {
    fn default() -> Self {
        Self {
            min_matched_terms: 0,
            vector_margin: 1.0,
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
    let raw = match &candidate.entity.content {
        crate::search_types::FragmentContent::Text { text } => text.clone(),
        crate::search_types::FragmentContent::Image { .. } => String::new(),
    };
    let mut out = std::collections::HashSet::new();
    for token in raw.split(|c: char| !c.is_alphanumeric()) {
        if token.is_empty() {
            continue;
        }
        out.insert(token.to_lowercase());
        for part in split_camel_token(token) {
            let lowered = part.to_lowercase();
            if !lowered.is_empty() {
                out.insert(lowered);
            }
        }
    }
    out
}

/// Split one raw token at camelCase boundaries: lower→Upper starts a
/// new part; an acronym run (`HTTPServer`) splits before the last
/// upper (`http`, `server`). Underscores already split upstream.
fn split_camel_token(token: &str) -> Vec<String> {
    let chars: Vec<char> = token.chars().collect();
    if chars.is_empty() {
        return Vec::new();
    }
    let mut parts = Vec::new();
    let mut start = 0;
    for i in 1..chars.len() {
        let prev = chars[i - 1];
        let curr = chars[i];
        let boundary = curr.is_uppercase()
            && (prev.is_lowercase()
                || (prev.is_uppercase()
                    && chars.get(i + 1).is_some_and(|next| next.is_lowercase())));
        if boundary {
            parts.push(chars[start..i].iter().collect());
            start = i;
        }
    }
    parts.push(chars[start..].iter().collect());
    parts
}

/// How many significant query terms one candidate's content mentions.
/// Token-set intersection, never substring: grounding is task-value
/// (does the evidence name the subject), not confidence in a string
/// match.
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
    // Fail-open: gating never empties a non-empty candidate set.
    if !drop.is_empty() && drop.len() >= candidates.len() {
        return GateReport {
            kept: candidates.len(),
            dropped: 0,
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
