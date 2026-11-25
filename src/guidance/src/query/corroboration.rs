//! Corroboration: lemma keys confirm precise hits, never
//! discover. Query concept keys join against the phrase postings of
//! precise candidates (identity across spellings and languages);
//! co-occurrence within one phrase window corroborates plain-text
//! proximity. Lemma-only matches have no anchor and yield nothing
//! by construction — the recall loop holds no lemma route.

use std::collections::{BTreeSet, HashMap};

/// Initial corroboration floor: one shared concept proves contact.
/// Re-derived on the same battery before any serving use.
pub const CORROBORATION_FLOOR: usize = 1;

/// Initial proximity window in phrase tokens. Re-derived on the
/// same battery before any serving use.
pub const CORROBORATION_WINDOW: usize = 5;

/// One candidate's corroboration verdict: shared concept keys plus
/// whether two query terms co-occur within the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Corroboration {
    /// Distinct query-side concept keys also naming the candidate.
    pub shared: usize,
    /// Two query terms co-occur within the window in one phrase.
    pub proximate: bool,
}

impl Corroboration {
    /// Corroborated iff shared keys reach the floor. The floor is
    /// Axis-P (producer agreement); trust needs the T-bar calibration.
    #[must_use]
    pub fn corroborated(&self, floor: usize) -> bool {
        self.shared >= floor.max(1)
    }
}

/// Corroborate one candidate's phrases against significant query
/// terms. Pure function of (phrases, terms, floor, window): the one
/// home later stages compose instead of reimplementing.
#[must_use]
pub fn corroborate(
    candidate_phrases: &[String],
    query_terms: &[String],
    floor: usize,
    window: usize,
) -> Corroboration {
    let _ = floor;
    if candidate_phrases.is_empty() || query_terms.is_empty() {
        return Corroboration {
            shared: 0,
            proximate: false,
        };
    }
    use super::canonical::concept_subwords;
    let query_subs: BTreeSet<String> = query_terms
        .iter()
        .flat_map(|term| concept_subwords(term))
        .collect();
    if query_subs.is_empty() {
        return Corroboration {
            shared: 0,
            proximate: false,
        };
    }
    let mut shared = BTreeSet::new();
    let mut proximate = false;
    for phrase in candidate_phrases {
        let tokens: Vec<String> = concept_subwords(phrase);
        for token in &tokens {
            if query_subs.contains(token) {
                shared.insert(token.clone());
            }
        }
        if query_terms.len() > 1 && window > 0 && !proximate {
            // Positions of tokens matching distinct query terms;
            // any windowed pair corroborates proximity.
            let mut hits: Vec<(usize, usize)> = Vec::new();
            for (term_index, term) in query_terms.iter().enumerate() {
                let wanted: BTreeSet<String> = concept_subwords(term).into_iter().collect();
                for (position, token) in tokens.iter().enumerate() {
                    if wanted.contains(token) {
                        hits.push((position, term_index));
                        break;
                    }
                }
            }
            hits.sort_unstable();
            for window_hits in hits.windows(2) {
                let (first_position, first_term) = window_hits[0];
                let (second_position, second_term) = window_hits[1];
                if first_term != second_term
                    && second_position.saturating_sub(first_position) <= window
                {
                    proximate = true;
                    break;
                }
            }
        }
        if proximate && shared.len() >= query_subs.len() {
            break;
        }
    }
    Corroboration {
        shared: shared.len(),
        proximate,
    }
}

/// Camel-aware significant subwords of one query: the same filter
/// as the funnel gate, but over camel-split subwords so single
/// symbols survive intact for phrase-identity lookup.
#[must_use]
pub fn corroboration_query_terms(query: &str) -> Vec<String> {
    let mut out = Vec::new();
    for sub in super::canonical::concept_subwords(query) {
        if sub.len() < 3
            || sub.chars().all(|c| c.is_ascii_digit())
            || super::funnel::SCAFFOLDING_STOPWORDS.contains(&sub.as_str())
        {
            continue;
        }
        if !out.contains(&sub) {
            out.push(sub);
        }
    }
    out
}

/// Report over one recall set: how many candidates corroborate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorroborationReport {
    /// Candidates examined.
    pub total: usize,
    /// Candidates corroborated at the floor.
    pub corroborated: usize,
}

/// Corroborate a whole candidate set against per-entity phrases.
#[must_use]
pub fn corroborate_set<S: ::std::hash::BuildHasher>(
    phrases_by_entity: &HashMap<String, Vec<String>, S>,
    query_terms: &[String],
    floor: usize,
    window: usize,
) -> CorroborationReport {
    let mut corroborated = 0_usize;
    for phrases in phrases_by_entity.values() {
        if corroborate(phrases, query_terms, floor, window).corroborated(floor) {
            corroborated += 1;
        }
    }
    CorroborationReport {
        total: phrases_by_entity.len(),
        corroborated,
    }
}

#[cfg(test)]
#[path = "../../tests/query_corroboration.rs"]
mod tests;
