//! Output-shaping heuristics: provider-prefix stripping, preamble
//! removal, malformed-response detection, and comment extraction.
//!
//! Pure string functions over untrusted model output — no I/O, no
//! model calls. Shared by the chat path, the decomposer, and router
//! transforms through the `client::` re-exports.
use common_core::string::contains_ignore_case;

/// Strips provider: prefix from model reference strings.
/// e.g. "ollama:embeddinggemma" → "embeddinggemma"
/// Same strip as `fluent_types::model_ref::model_name` — deliberately NOT
/// composed: the LLM boundary (`no_domain_imports`, `lint-llm-boundary`)
/// forbids `fluent-llm` importing domain crates.
pub fn model_name(model_ref: &str) -> &str {
    model_ref
        .split_once(':')
        .map_or(model_ref, |(_, name)| name)
}

/// Removes think-block tags from LLM output (e.g. `<think>reasoning</think>`).
/// Canonical owner is [`crate::thinking`]; kept here so existing
/// `fluent_llm::strip_think_block` / `client::strip_think_block` imports work.
pub use crate::thinking::strip_think_block;

/// Removes leading preamble lines from LLM output.
pub fn strip_preamble(text: &str) -> &str {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return trimmed;
    }
    let first_newline = trimmed.find('\n').unwrap_or(trimmed.len());
    let first_line = &trimmed[..first_newline];
    let first_lower = first_line.to_lowercase();

    let preambles = [
        "let's ",
        "let me ",
        "we need to ",
        "here's ",
        "here is ",
        "i'll ",
        "i will ",
        "the answer is ",
        "to answer ",
        "okay, ",
        "ok, ",
        "sure, ",
        "alright, ",
    ];

    for &preamble in &preambles {
        if first_lower.starts_with(preamble) {
            if first_newline >= trimmed.len() {
                return "";
            }
            return trimmed[first_newline + 1..].trim();
        }
    }
    trimmed
}

const LLM_PREAMBLE_PATTERNS: &[&str] = &[
    "here's a",
    "here is a",
    "i'll ",
    "to summarize",
    "okay,",
    "ok,",
    "we need ",
    "let's think",
    "let's craft",
    "let's count",
    "let me think",
    "i need to ",
];

/// Returns true if the LLM response appears malformed.
pub fn is_malformed_response(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    if llm_has_dangling_end(trimmed) {
        return true;
    }
    let rtrimmed = trimmed.trim_end_matches([' ', '\t']);
    if !rtrimmed.is_empty() && rtrimmed.ends_with('?') {
        return true;
    }
    if llm_is_generic_self_ref(trimmed) {
        return true;
    }
    if llm_is_overly_generic(trimmed) {
        return true;
    }
    for &pattern in LLM_PREAMBLE_PATTERNS {
        if contains_ignore_case(trimmed, pattern) {
            return true;
        }
    }
    false
}

fn llm_has_dangling_end(body: &str) -> bool {
    let trimmed = body.trim_end_matches([' ', '\t', '.', '?']);
    if trimmed.is_empty() {
        return false;
    }
    let last_word = trimmed.rsplit(' ').next().unwrap_or("");
    let danglers = ["of", "in", "for", "from", "with", "to", "a", "an", "the"];
    danglers.iter().any(|&d| last_word.eq_ignore_ascii_case(d))
}

fn llm_is_generic_self_ref(body: &str) -> bool {
    let patterns = [
        "this function",
        "this method",
        "this class",
        "this struct",
        "this type",
        "this module",
    ];
    let trimmed = body.trim_end_matches([' ', '\t', '\r', '\n', '.']);
    patterns.iter().any(|&p| trimmed.eq_ignore_ascii_case(p))
}

fn llm_is_overly_generic(body: &str) -> bool {
    let generics = [
        "function",
        "method",
        "helper",
        "util",
        "utility",
        "handler",
        "callback",
        "wrapper",
        "implementation",
    ];
    let trimmed = body.trim_end_matches([' ', '\t', '\r', '\n', '.']);
    if trimmed.len() > 20 {
        return false;
    }
    if trimmed.contains(' ') {
        return false;
    }
    generics.iter().any(|&g| trimmed.eq_ignore_ascii_case(g))
}

/// Extracts content from `<comment>` tags in LLM output.
pub fn extract_comment_tag(text: &str) -> Option<&str> {
    let start = text.find("<comment>")?;
    let content_start = start + 9;
    let end = text[content_start..].find("</comment>")?;
    let content = text[content_start..content_start + end].trim();
    if content.is_empty() {
        None
    } else {
        Some(content)
    }
}

/// Returns true if text is blank or a plausible doc comment.
pub fn is_blank_or_plausible(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.len() < 3 {
        return false;
    }
    !is_malformed_response(trimmed)
}
