use super::*;

#[test]
fn lower_dedup_push_collapses_case_variants_and_empties() {
    let mut out = Vec::new();
    lower_dedup_push(&mut out, "Find");
    lower_dedup_push(&mut out, "find");
    lower_dedup_push(&mut out, "");
    lower_dedup_push(&mut out, "gamma");
    assert_eq!(out, vec!["find".to_string(), "gamma".to_string()]);
}

#[test]
fn split_tokens_edges() {
    assert!(split_tokens("").is_empty(), "expected empty");
    assert_eq!(
        split_tokens("Foo.Bar"),
        vec!["foo".to_string(), "bar".to_string()]
    );
    // Underscore is not alphanumeric: it splits too.
    assert_eq!(
        split_tokens("foo_bar"),
        vec!["foo".to_string(), "bar".to_string()]
    );
    assert_eq!(
        split_tokens("a::b c-d"),
        vec![
            "a".to_string(),
            "b".to_string(),
            "c".to_string(),
            "d".to_string()
        ]
    );
    // Duplicates preserved; empties dropped.
    assert_eq!(split_tokens("x..x"), vec!["x".to_string(), "x".to_string()]);
}

#[test]
fn symbol_names_edges() {
    assert!(symbol_names("").is_empty(), "expected empty");
    assert_eq!(
        symbol_names("foo bar foo"),
        vec!["foo".to_string(), "bar".to_string()]
    );
    assert_eq!(symbol_names("~temp"), vec!["~temp".to_string()]);
    assert!(symbol_names("a:b:c").is_empty(), "expected empty");
    assert_eq!(symbol_names("café"), vec!["caf".to_string()]);
}

#[test]
fn symbol_name_from_token_edges() {
    assert_eq!(symbol_name_from_token("foo::"), Some("foo".to_string()));
    assert_eq!(symbol_name_from_token("::foo"), Some("foo".to_string()));
    assert_eq!(
        symbol_name_from_token("Foo::Bar::baz"),
        Some("Bar::baz".to_string())
    );
    assert_eq!(symbol_name_from_token(""), None);
    assert_eq!(symbol_name_from_token("::"), None);
}

#[test]
fn is_identifier_shaped_separates_names_from_prose() {
    // camelCase, PascalCase, snake_case, and `::` paths are names;
    // a sentence-start capital is prose, and a bare lowercase word
    // is a topic term, never an exact name.
    assert!(is_identifier_shaped("ReadEngine"));
    assert!(is_identifier_shaped("explain_with_judge"));
    assert!(is_identifier_shaped("guidance::explain"));
    assert!(is_identifier_shaped("camelCase"));
    assert!(!is_identifier_shaped("Router"));
    assert!(!is_identifier_shaped("router"));
    assert!(!is_identifier_shaped("guide"));
}

#[test]
fn is_identifier_shaped_rejects_all_caps_without_separator() {
    assert!(!is_identifier_shaped("API"));
    assert!(!is_identifier_shaped("README"));
    assert!(!is_identifier_shaped("A"));
    assert!(is_identifier_shaped("FOO_BAR"));
    assert!(is_identifier_shaped("ReadEngine"));
}

#[test]
fn camel_subtokens_name_identifier_constituents() {
    // Shared home (moved from the recall gate): lower→Upper starts a
    // part, acronym runs split before the last upper, and the set
    // carries both wholes and parts, lowercased — never substring.
    assert_eq!(split_camel_token("LlamaServer"), vec!["Llama", "Server"]);
    assert_eq!(split_camel_token("HTTPServer"), vec!["HTTP", "Server"]);
    let set = tokens_with_camel_subtokens("fn supervise(servers: &[LlamaServer])");
    assert!(set.contains("llama"), "{set:?}");
    assert!(set.contains("server"), "{set:?}");
    assert!(set.contains("supervise"), "{set:?}");
    assert!(!set.contains("llam"), "{set:?}");
}
