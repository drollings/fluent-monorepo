//! Cross-language symbol resolution over canonical concept keys.
//!
//! A counterpart holds iff every cue agrees: same [`CodeSymbolType`],
//! same scope shape (both top-level or both scoped — scope NAMES are
//! language-native and never compared), same canonical name key
//! (exact spelling always; key equality only when fuzzy matching is
//! authorized), and compatible call shapes (shared callee keys, or a
//! side that declares no callees and therefore makes no claim).
//! Conjunction, not scoring: homonyms (same token, unrelated
//! meaning) fail at least one cue by construction.

use super::canonical::{callee_keys, concept_key};
use crate::search_types::CodeSymbolType;
use std::collections::BTreeSet;

/// One resolvable symbol: name, kind, scope shape, and callee keys.
/// Built from harvested/indexed rows by the caller (index shapes
/// differ per language; this struct is the shared comparison
/// vocabulary).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvableSymbol {
    /// Declared name (language-native spelling).
    pub name: String,
    /// Symbol kind in the shared vocabulary.
    pub kind: CodeSymbolType,
    /// Whether the symbol is lexically scoped (method/member) as
    /// opposed to top-level. Shape only — scope names are never
    /// compared across languages.
    pub scoped: bool,
    /// Canonical keys of raw callee names.
    pub calls: BTreeSet<String>,
}

impl ResolvableSymbol {
    /// Build from harvested parts: scope shape from the breadcrumb,
    /// callee keys canonicalized (empty sides make no claim).
    pub fn new(name: &str, kind: CodeSymbolType, scope: &[String], callees: &[String]) -> Self {
        Self::with_raw_calls(name, kind, !scope.is_empty(), callees)
    }

    /// Build from resolved parts: the shared constructor the core
    /// vocabulary builder and serving loaders compose, so both sides
    /// canonicalize callee keys identically.
    pub fn with_raw_calls(
        name: &str,
        kind: CodeSymbolType,
        scoped: bool,
        raw_calls: &[String],
    ) -> Self {
        Self {
            name: name.to_string(),
            kind,
            scoped,
            calls: callee_keys(raw_calls),
        }
    }

    /// Canonical key of this symbol's own name.
    #[must_use]
    pub fn key(&self) -> String {
        concept_key(&self.name)
    }
}

/// One resolved counterpart: the winning candidate plus the cues
/// that agreed (audit trail, never a bare score).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Counterpart {
    /// Counterpart symbol name (language-native spelling).
    pub name: String,
    /// Its kind (always equals the query kind).
    pub kind: CodeSymbolType,
    /// Its canonical key (always equals the query key).
    pub key: String,
    /// Shared callee keys witnessing the call-shape agreement.
    pub shared_callees: Vec<String>,
}

/// Build resolution vocabularies from one file's extraction: rows
/// keyed by (name, kind, scope shape) with callee keys unioned
/// across same-keyed entities. The union is the M9 entity-shape
/// note (Rust splits struct//impl, C++ merges inline bodies):
/// unioning same-keyed rows is what lets one vocabulary serve both
/// languages without favoring either home's row shape.
#[must_use]
pub fn symbols_for_resolution(
    fragments: &[crate::extractor::PreparedFragment],
    harvested: &crate::extractor::code::HarvestedFile,
) -> Vec<ResolvableSymbol> {
    use std::collections::HashMap;
    // Keyed by (name, scope shape) throughout: one name can serve
    // two shapes (a C++ constructor is a scoped Function sharing its
    // struct's Class name), and merging across shapes would invent a
    // chimera neither language extracted.
    let mut kinds: HashMap<(&str, bool), CodeSymbolType> = HashMap::new();
    for fragment in fragments {
        if let Some(crate::extractor::FragmentMetadata::Code {
            symbol_type,
            symbol_name: Some(name),
            scope,
            ..
        }) = &fragment.metadata
        {
            kinds
                .entry((name.as_str(), scope.is_some()))
                .or_insert(*symbol_type);
        }
    }
    let mut calls_by_symbol: HashMap<(&str, bool), Vec<String>> = HashMap::new();
    for symbol in &harvested.symbols {
        if let Some(name) = symbol.name.as_deref() {
            let scoped = !symbol.scope.is_empty();
            calls_by_symbol
                .entry((name, scoped))
                .or_default()
                .extend(symbol.calls.iter().cloned());
        }
    }
    let mut out = Vec::new();
    for ((name, scoped), kind) in kinds {
        // Union across same-keyed harvest rows; a side that declares
        // no callees makes no claim (the resolver treats empty as
        // abstain, never as a veto). One canonicalization home for
        // core and serving alike.
        let raw: Vec<String> = calls_by_symbol.remove(&(name, scoped)).unwrap_or_default();
        out.push(ResolvableSymbol::with_raw_calls(name, kind, scoped, &raw));
    }
    out.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.scoped.cmp(&b.scoped)));
    out
}

/// Resolve one query symbol against target-language candidates.
/// Exact spellings always match; key equality additionally matches
/// when `allow_fuzzy` authorizes the canonical route. Empty names or
/// keys never match. Deterministic: ties break by candidate name.
#[must_use]
pub fn resolve_counterpart(
    query: &ResolvableSymbol,
    candidates: &[ResolvableSymbol],
    allow_fuzzy: bool,
) -> Option<Counterpart> {
    if query.name.trim().is_empty() || query.key().is_empty() {
        return None;
    }
    let mut best: Option<(bool, usize, String, &ResolvableSymbol)> = None;
    for candidate in candidates {
        // Cue 1: kind equality (a `sync` function is never a `sync`
        // struct, whatever the spelling).
        if candidate.kind != query.kind {
            continue;
        }
        // Cue 2: scope-shape equality (top-level vs scoped). Scope
        // names are language-native and never compared.
        if candidate.scoped != query.scoped {
            continue;
        }
        // Cue 3: name — exact spelling, or the canonical key when
        // the fuzzy route is authorized. Empty keys never match.
        let candidate_key = candidate.key();
        if candidate_key.is_empty() {
            continue;
        }
        let exact = candidate.name == query.name;
        if !exact && (!allow_fuzzy || candidate_key != query.key()) {
            continue;
        }
        // Cue 4: call shape — shared callee keys, or a side that
        // declares none and therefore makes no claim (abstain, never
        // a veto: inline bodies create spurious same-name claims on
        // one side only). Two non-empty disjoint sets reject.
        let shared: Vec<String> = query
            .calls
            .intersection(&candidate.calls)
            .cloned()
            .collect();
        if !query.calls.is_empty() && !candidate.calls.is_empty() && shared.is_empty() {
            continue;
        }
        // Exact spellings outrank key matches; then larger call
        // overlap; then name order. Deterministic by construction.
        let better = match &best {
            None => true,
            Some((best_exact, best_overlap, best_name, _)) => {
                (exact, shared.len(), &candidate.name) > (*best_exact, *best_overlap, best_name)
            }
        };
        if better {
            best = Some((exact, shared.len(), candidate.name.clone(), candidate));
        }
    }
    best.map(|(_, _, _, candidate)| {
        let mut shared: Vec<String> = query
            .calls
            .intersection(&candidate.calls)
            .cloned()
            .collect();
        shared.sort();
        Counterpart {
            name: candidate.name.clone(),
            kind: candidate.kind,
            key: candidate.key(),
            shared_callees: shared,
        }
    })
}

#[cfg(test)]
#[path = "../../tests/bilingual.rs"]
mod tests;
