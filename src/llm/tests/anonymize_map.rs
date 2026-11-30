use super::*;
use std::collections::HashMap;

fn mapped(original: &str, anonymized: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    build_anonymize_map(original, anonymized, &mut map);
    map
}

#[test]
fn identical_texts_yield_empty_map() {
    assert!(
        mapped("hello world", "hello world").is_empty(),
        "expected empty"
    );
    assert!(mapped("", "").is_empty(), "expected empty");
}

#[test]
fn single_placeholder_keys_by_placeholder_name() {
    let original = "hello alice@example.com world";
    let anonymized = "hello [EMAIL] world";
    let map = mapped(original, anonymized);
    assert_eq!(map.len(), 1);
    assert_eq!(
        map.get("[EMAIL]").map(String::as_str),
        Some("alice@example.com")
    );
}

#[test]
fn repeated_placeholder_gets_distinct_keys() {
    // Two occurrences must map to two distinct keys (no consumer parses
    // the disambiguation suffix, so only uniqueness is pinned — the exact
    // suffix spelling is internal).
    let map = mapped(
        "a alice@example.com b bob@example.com c",
        "a [EMAIL] b [EMAIL] c",
    );
    assert_eq!(map.len(), 2, "one entry per occurrence");
    assert!(
        map.keys().all(|k| k.starts_with("[EMAIL]")),
        "both keys disambiguate the same placeholder"
    );
    let mut values: Vec<&str> = map.values().map(String::as_str).collect();
    values.sort_unstable();
    assert_eq!(values, vec!["alice@example.com", "bob@example.com"]);
}

#[test]
fn distinct_placeholders_map_independently() {
    let map = mapped(
        "mail a@b.com call 555-123-4567",
        "mail [EMAIL] call [PHONE]",
    );
    assert_eq!(map.len(), 2);
    assert!(map.contains_key("[EMAIL]"));
    assert!(map.contains_key("[PHONE]"));
}

#[test]
fn second_call_overwrites_same_key() {
    // Per-call counters restart, so the second call overwrites `[EMAIL]`;
    // accumulation across calls is the caller's shape (verbatim).
    let mut map = HashMap::new();
    build_anonymize_map("hi alice@example.com", "hi [EMAIL]", &mut map);
    build_anonymize_map("hi bob@example.com", "hi [EMAIL]", &mut map);
    assert_eq!(map.len(), 1);
    assert_eq!(
        map.get("[EMAIL]").map(String::as_str),
        Some("bob@example.com")
    );
}

#[test]
fn overlong_bracket_span_is_not_a_placeholder() {
    // `[...]` longer than 64 chars is walked byte-wise, never a map key.
    let long = format!("[{}]", "x".repeat(64));
    assert!(long.len() > 64);
    let map = mapped(&format!("v {long} w"), &format!("v {long} w"));
    assert!(map.is_empty(), "expected empty");
}

#[test]
fn round_trips_through_anonymize() {
    // The production pairing: `anonymize` output diffed against its input
    // yields one entry per redaction, keyed by placeholder.
    let original = "Contact user@example.com or call 555-123-4567";
    let anonymized = anonymize(original);
    assert_ne!(anonymized, original);
    let map = mapped(original, &anonymized);
    assert_eq!(map.len(), 2);
    assert!(map.contains_key("[EMAIL]"));
    assert!(map.contains_key("[PHONE]"));
}
