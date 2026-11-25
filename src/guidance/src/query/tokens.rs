//! Token helpers for the search pipeline: lowercase/dedup collectors,
//! separator splitting, and code-symbol name extraction.
//!
//! Canonical home for the bespoke
//! tokenizers previously duplicated in `guidance-core` (`graph_index`,
//! `search_types`). Deliberately non-canonical here:
//! - CJK bigrams/predicates live in `common_core::string` (shared by the
//!   index side and the FTS query side; `db.rs` already composes them).
//! - Char-boundary flooring is `str::floor_char_boundary` (std).
//! - Word/predicate helpers (`contains_any`, …) stay in
//!   `common_core::string`.

use std::collections::HashSet;

/// Lowercase `value` and push it unless empty or already present
/// (order-preserving dedup). Source: `graph_index::push_lower`.
pub fn lower_dedup_push(out: &mut Vec<String>, value: &str) {
    let lowered = value.to_lowercase();
    if !lowered.is_empty() && !out.contains(&lowered) {
        out.push(lowered);
    }
}

/// Split on non-alphanumeric separators, lowercase, drop empties.
/// Duplicates are preserved (collect into a `HashSet` for membership, as
/// `role_overlap` does). Underscore splits (it is not alphanumeric), so
/// `Foo.Bar` and `foo_bar` both split. Source: `graph_index::extend_tokens`.
#[must_use]
pub fn split_tokens(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|token| !token.is_empty())
        .collect()
}

/// Query tokens that name code symbols, minus the keyword stoplist.
/// Source: `pipeline/search/index.ts` (`extractSymbolNames`), via
/// `guidance-core::search_types::extract_symbol_names` (moved, not copied).
#[must_use]
pub fn symbol_names(query: &str) -> Vec<String> {
    const KEYWORDS: &[&str] = &[
        "class",
        "struct",
        "enum",
        "interface",
        "function",
        "method",
        "type",
        "const",
        "let",
        "var",
        "namespace",
        "where",
        "find",
        "explain",
    ];
    let mut names = HashSet::new();
    let mut ordered = Vec::new();
    let bytes = query.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let is_start = |b: u8| b.is_ascii_alphabetic() || b == b'_' || b == b'~';
        if !is_start(bytes[i]) {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < bytes.len()
            && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'_' | b'~' | b':'))
        {
            j += 1;
        }
        let token = &query[i..j];
        if !KEYWORDS.contains(&token.to_ascii_lowercase().as_str()) {
            if let Some(name) = symbol_name_from_token(token) {
                if names.insert(name.clone()) {
                    ordered.push(name);
                }
            }
        }
        i = j;
    }
    ordered
}

/// Owner-aware symbol name: keeps `Owner::name` only for uppercase owners.
/// Source: `pipeline/search/index.ts` (`symbolNameFromToken`), via
/// `guidance-core::search_types::symbol_name_from_token` (moved, not copied).
#[must_use]
pub fn symbol_name_from_token(token: &str) -> Option<String> {
    let parts: Vec<&str> = token.split("::").filter(|p| !p.is_empty()).collect();
    let name = parts.last().copied().unwrap_or(token);
    let valid = |s: &str| {
        let mut chars = s.chars();
        matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_' || c == '~')
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '~')
    };
    if !valid(name) {
        return None;
    }
    if parts.len() < 2 {
        return Some(name.to_string());
    }
    let owner = parts[parts.len() - 2];
    if owner.starts_with(|c: char| c.is_ascii_uppercase() || c == '_' || c == '~') {
        return Some(format!("{owner}::{name}"));
    }
    Some(name.to_string())
}

/// Identifier-shaped: separators (`_`, `::`) win, else mixed-case
/// ASCII (an upper beyond the first plus a lower). All-caps prose
/// and single letters read as topics, not exact names. Single home
/// for the shape rule the read plane and the jump index share.
#[must_use]
pub fn is_identifier_shaped(name: &str) -> bool {
    if name.len() < 2 {
        return false;
    }
    if name.contains('_') || name.contains("::") {
        return true;
    }
    let mut upper = false;
    let mut lower = false;
    for c in name.chars().skip(1) {
        if c.is_ascii_uppercase() {
            upper = true;
        } else if c.is_ascii_lowercase() {
            lower = true;
        }
    }
    upper && lower
}

/// Split one raw token at camelCase boundaries: lower→Upper starts a
/// new part; an acronym run (`HTTPServer`) splits before the last
/// upper (`http`, `server`). Underscores already split upstream.
/// Single home: the recall gate and the term-lead scorer share it so
/// identifier evidence cannot diverge between the two.
#[must_use]
pub fn split_camel_token(token: &str) -> Vec<String> {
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

/// Token set of one text with camelCase sub-tokens, lowercased:
/// grounding is task-value (does the evidence name the subject),
/// never substring. Shared by the recall gate's candidate evidence
/// and the term-lead scorer's comment/signature evidence.
#[must_use]
pub fn tokens_with_camel_subtokens(text: &str) -> std::collections::HashSet<String> {
    let mut out = std::collections::HashSet::new();
    for raw in text.split(|c: char| !c.is_alphanumeric()) {
        if raw.is_empty() {
            continue;
        }
        out.insert(raw.to_lowercase());
        for part in split_camel_token(raw) {
            let lowered = part.to_lowercase();
            if !lowered.is_empty() {
                out.insert(lowered);
            }
        }
    }
    out
}

#[cfg(test)]
#[path = "../../tests/tokens.rs"]
mod tests;
