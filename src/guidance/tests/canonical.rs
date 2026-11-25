//! Canonical key unit pins: spelling structure, never meaning.
use super::*;

#[test]
fn snake_camel_and_shout_share_one_key() {
    assert_eq!(concept_key("parity_add"), "add+parity");
    assert_eq!(concept_key("parityAdd"), "add+parity");
    assert_eq!(concept_key("PARITY_ADD"), "add+parity");
}

#[test]
fn different_words_key_differently() {
    assert_ne!(concept_key("totalize"), concept_key("computeTotal"));
    assert_ne!(concept_key("bump"), concept_key("advance"));
}

#[test]
fn empty_names_key_empty_and_never_match() {
    assert_eq!(concept_key(""), "");
    assert_eq!(concept_key("___"), "");
}

#[test]
fn acronyms_split_before_the_last_upper() {
    // Shared splitter behavior, pinned at the boundary: HTTPServer
    // is http+server on every caller of the key.
    assert_eq!(concept_key("HTTPServer"), "http+server");
}

#[test]
fn callee_keys_drop_empties_and_dedup() {
    let keys = callee_keys(&[
        "parityAdd".to_string(),
        "parity_add".to_string(),
        String::new(),
    ]);
    assert_eq!(keys.len(), 1);
    assert!(keys.contains("add+parity"));
}
