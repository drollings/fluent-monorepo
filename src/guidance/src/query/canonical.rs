//! Canonical concept keys for cross-language symbol resolution:
//! the sorted lowercase subword multiset of one identifier.
//!
//! `parity_add`, `parityAdd`, and `PARITY_ADD` share `add+parity`;
//! `totalize` and `computeTotal` do not — keys are spelling
//! structure, never meaning. Meaning is the resolver's conjunction
//! of cues (name key, kind, scope shape, callee keys); a shared key
//! alone resolves nothing. Splitting composes the two shared
//! splitters and keeps only the parts: whole-token forms would pin
//! spellings apart, which is exactly the boundary the keys exist to
//! cross — never a second tokenizer.

/// Canonical key for one code symbol name: sorted lowercase
/// subwords, `+`-joined. Empty names key empty; empty keys never
/// match (the resolver rejects them before comparing).
#[must_use]
pub fn concept_key(symbol: &str) -> String {
    let mut parts = concept_subwords(symbol);
    parts.sort();
    parts.join("+")
}

/// Canonical subwords of one name: the shared splitter both key
/// flavors compose over. Sorted for linking (`concept_key`),
/// ordered for identity (`phrase_key`); one splitter, never two.
pub(crate) fn concept_subwords(symbol: &str) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    // Separator rule shared with `split_tokens` (non-alphanumeric
    // splits), but case must survive until after the camel split:
    // `split_tokens` lowercases first, which fuses `parityAdd` into
    // one token. The camel splitter is shared, never reimplemented.
    for raw in symbol.split(|c: char| !c.is_alphanumeric()) {
        if raw.is_empty() {
            continue;
        }
        for part in super::tokens::split_camel_token(raw) {
            let lowered = part.to_lowercase();
            if !lowered.is_empty() {
                parts.push(lowered);
            }
        }
    }
    parts
}

/// Canonical keys for a callee-name set: one key per name, empty
/// names dropped. Set-valued: the resolver intersects these, so a
/// side that declares no callees makes no claim either way.
#[must_use]
pub fn callee_keys(callees: &[String]) -> std::collections::BTreeSet<String> {
    callees
        .iter()
        .map(|callee| concept_key(callee))
        .filter(|key| !key.is_empty())
        .collect()
}

/// Ordered phrase key: lowercase words in written order,
/// single-spaced. Identity for descriptive phrases (doc sentences,
/// headings, qualified names) — the same words in a different
/// order are a different phrase. Shares the splitter with
/// `concept_key` (one splitter, two key flavors: ordered identity
/// here, sorted linking there).
#[must_use]
pub fn phrase_key(phrase: &str) -> String {
    concept_subwords(phrase).join(" ")
}

#[cfg(test)]
#[path = "../../tests/canonical.rs"]
mod tests;
