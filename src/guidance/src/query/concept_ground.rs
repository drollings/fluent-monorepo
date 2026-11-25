//! Taxonomy groundedness for concept search (task-value axis, not producer
//! confidence): whether a member name resolves to a registered concept.
//!
//! Pure string-in/verdict-out over the shared primitives —
//! `crate::query::tokens::split_tokens` (tokenization, no second splitter),
//! `fluent_concept::normalize::{token_variants, lemma_to_curies}` (plural
//! handling + curie fallbacks, no second table), `ConceptStore::resolve_name`
//! (lookup). Reads the store, never gates on it: readiness and unknown names
//! yield `Unknown`, and callers decide what `Unknown` means (rerank, never
//! filter, until a calibrated threshold earns a gate).

/// Taxonomy verdict for one member name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Taxonomy groundedness for concept search (task-value axis, not producer
/// confidence): whether a member name resolves to a registered concept.
///
/// Pure string-in/verdict-out over the shared primitives —
/// `crate::query::tokens::split_tokens` (tokenization, no second splitter),
/// `fluent_concept::normalize::{token_variants, lemma_to_curies}` (plural
/// handling + curie fallbacks, no second table), `ConceptStore::resolve_name`
/// (lookup). Reads the store, never gates on it: readiness and unknown names
/// yield `Unknown`, and callers decide what `Unknown` means (rerank, never
/// filter, until a calibrated threshold earns a gate).
/// Taxonomy verdict for one member name.
pub enum MemberGroundedness {
    /// At least one name token resolves to a registered concept.
    Grounded,
    /// No token resolves (novel term, empty name, or unloaded store) —
    /// unknown, never wrong.
    Unknown,
}

/// Whether a member name resolves to a registered concept: any token hit
/// grounds the member. Total over inputs (never errors, never panics).
#[must_use]
pub fn member_groundedness(
    name: &str,
    store: &dyn fluent_concept::ConceptStore,
) -> MemberGroundedness {
    for token in crate::query::tokens::split_tokens(name) {
        for variant in fluent_concept::normalize::token_variants(&token) {
            for curie in fluent_concept::normalize::lemma_to_curies(&variant) {
                if store.resolve_name(&curie).is_ok() {
                    return MemberGroundedness::Grounded;
                }
            }
        }
    }
    MemberGroundedness::Unknown
}

/// Stable grounded-first partition of gate-passing member names: grounded
/// members keep their relative order up front, unknown members keep theirs
/// behind. Membership always preserved (reorder, never filter) — the only
/// composition the uncalibrated axis is trusted with.
#[must_use]
pub fn grounded_first(names: Vec<String>, store: &dyn fluent_concept::ConceptStore) -> Vec<String> {
    let mut grounded = Vec::new();
    let mut unknown = Vec::new();
    for name in names {
        if member_groundedness(&name, store) == MemberGroundedness::Grounded {
            grounded.push(name);
        } else {
            unknown.push(name);
        }
    }
    grounded.extend(unknown);
    grounded
}

#[cfg(test)]
#[path = "../../tests/query_concept_ground.rs"]
mod tests;

#[cfg(test)]
#[path = "../../tests/capability_decision.rs"]
mod capability_decision_tests;
