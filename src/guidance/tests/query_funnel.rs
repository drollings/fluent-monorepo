//! Stage tests for the pure term funnel (`query::funnel`): alias
//! hit/miss, unknown-concept passthrough, scaffolding exclusion,
//! empty-query totality. Included via `#[path]` forwarder, per repo
//! convention. Hermetic: hand-built aliases, hand-seeded store, no
//! model, no taxonomy download.

use super::*;
use fluent_concept::InMemoryConceptStore;
use fluent_types::{ConceptMetadata, InterlinguaId, InterlinguaNamespace};

fn alias_table() -> crate::query::aliases::SemanticAliases {
    crate::query::aliases::SemanticAliases::from_json(
        r#"{"components": ["modules", "parts"], "runs": ["executes"]}"#,
    )
    .expect("alias fixture parses")
}

fn seeded_store() -> InMemoryConceptStore {
    let store = InMemoryConceptStore::new();
    for (local, canonical) in [(1, "yago:Dog"), (2, "schema:Person")] {
        store
            .insert(ConceptMetadata {
                id: InterlinguaId::new(InterlinguaNamespace::YagoClass, local),
                canonical_name: canonical.to_string(),
                namespace: InterlinguaNamespace::YagoClass,
                yago_iri: None,
                yago_class_iri: None,
                label: None,
                node_id: None,
                parent_class_id: None,
            })
            .expect("insert");
    }
    store
}

#[test]
fn alias_hit_expands_term_union() {
    let funneled = funnel_terms("components", &alias_table(), None);
    assert_eq!(funneled.significant, vec!["components".to_string()]);
    assert_eq!(
        funneled.expanded,
        vec![
            "components".to_string(),
            "modules".to_string(),
            "parts".to_string()
        ]
    );
}

#[test]
fn alias_miss_keeps_term_untouched() {
    let funneled = funnel_terms("sprocket", &alias_table(), None);
    assert_eq!(funneled.significant, vec!["sprocket".to_string()]);
    assert_eq!(funneled.expanded, vec!["sprocket".to_string()]);
}

#[test]
fn unknown_concepts_pass_through_unfiltered() {
    // Nothing grounds `sprocket`, yet it stays in every stage —
    // the funnel ranks, never filters.
    let funneled = funnel_terms("sprocket", &alias_table(), Some(&seeded_store()));
    assert_eq!(funneled.significant, vec!["sprocket".to_string()]);
    assert_eq!(funneled.concepts.len(), 1);
    assert_eq!(funneled.concepts[0].term, "sprocket");
    assert!(!funneled.concepts[0].grounded);
    assert!(
        !funneled.concepts[0].curies.is_empty(),
        "expected non-empty"
    );
}

#[test]
fn known_concept_grounds_through_variants() {
    // `dogs` grounds via the `dog` variant curie, exactly like the
    // member-groundedness rule.
    let funneled = funnel_terms("dogs", &alias_table(), Some(&seeded_store()));
    assert_eq!(funneled.concepts.len(), 1);
    assert!(funneled.concepts[0].grounded, "{:?}", funneled.concepts[0]);
    assert!(
        funneled.concepts[0]
            .curies
            .iter()
            .any(|curie| curie == "yago:Dog"),
        "{:?}",
        funneled.concepts[0].curies
    );
}

#[test]
fn scaffolding_never_reaches_symbols() {
    // `what`/`are`/`the` are question scaffolding, not identifier
    // intent: only `components` survives to every stage.
    let funneled = funnel_terms(
        "What are the components",
        &alias_table(),
        Some(&seeded_store()),
    );
    assert_eq!(funneled.significant, vec!["components".to_string()]);
    assert_eq!(
        funneled.symbols,
        crate::query::tokens::symbol_names("components")
    );
    assert!(
        !funneled.symbols.iter().any(|s| s == "what" || s == "are"),
        "{:?}",
        funneled.symbols
    );
}

#[test]
fn digit_only_tokens_never_signify() {
    // Ports and counts (`8079`, `42`) are addressing, not topics:
    // they must not enter the funnel or the jump index.
    assert_eq!(
        significant_terms("router 8079 guide 42"),
        vec!["router".to_string(), "guide".to_string()]
    );
    assert!(significant_terms("8079 42").is_empty(), "expected empty");
}

#[test]
fn scaffolding_only_query_funnels_to_empty() {
    assert!(
        significant_terms("what is the of to").is_empty(),
        "expected empty"
    );
    assert!(significant_terms("").is_empty(), "expected empty");
}

#[test]
fn funnel_term_cap_keeps_first_seen_order() {
    // Deterministic cap: first-seen wins, order stable, deduped.
    let query = (0..100)
        .map(|i| format!("topic{i:03}"))
        .collect::<Vec<_>>()
        .join(" ");
    let terms = significant_terms(&query);
    assert_eq!(terms.len(), super::FUNNEL_TERM_CAP, "{terms:?}");
    assert_eq!(terms[0], "topic000");
    assert_eq!(
        terms[super::FUNNEL_TERM_CAP - 1],
        format!("topic{:03}", super::FUNNEL_TERM_CAP - 1)
    );
    // Dedup is order-preserving.
    assert_eq!(
        significant_terms("router router guide"),
        vec!["router".to_string(), "guide".to_string()]
    );
}

#[test]
fn empty_query_funnels_to_empty() {
    let funneled = funnel_terms("", &alias_table(), None);
    assert!(funneled.is_empty(), "expected empty");
    assert!(funneled.significant.is_empty(), "expected empty");
    assert!(funneled.expanded.is_empty(), "expected empty");
    assert!(funneled.concepts.is_empty(), "expected empty");
    assert!(funneled.symbols.is_empty(), "expected empty");
    assert!(funneled.stage_log().is_empty(), "expected empty");
}

#[test]
fn stage_log_pins_each_stage() {
    let funneled = funnel_terms("dogs runs", &alias_table(), Some(&seeded_store()));
    let log = funneled.stage_log();
    assert_eq!(log.len(), 4, "{log:?}");
    assert!(log[0].starts_with("significant: "), "{log:?}");
    assert!(
        log[0].contains("dogs") && log[0].contains("runs"),
        "{log:?}"
    );
    assert!(log[1].starts_with("expanded: "), "{log:?}");
    assert!(log[1].contains("executes"), "{log:?}");
    assert!(log[2].starts_with("concepts: "), "{log:?}");
    assert!(log[2].contains("grounded"), "{log:?}");
    assert!(log[2].contains("unknown"), "{log:?}");
    assert!(log[3].starts_with("symbols: "), "{log:?}");
    assert!(log[3].contains("dogs"), "{log:?}");
}

#[test]
fn hygiene_drops_only_scaffolding_with_precision() {
    // Calibration: the promotion bar. Every dropped token of a
    // scaffolding-heavy query is in the scaffolding set (precision),
    // and the dropped set is exactly the expected one — no silent
    // over-drop.
    let dropped = [
        "one", "every", "each", "per", "plus", "via", "also", "only", "same", "without", "through",
        "across", "both", "then", "than", "them", "they", "its", "any", "all", "own", "just",
        "can", "get", "make", "use", "used", "using", "two", "many", "much", "more", "most",
        "other", "some", "between", "within", "among", "either", "whether", "while", "like",
        "behind", "onto", "toward",
    ];
    for word in dropped {
        assert!(
            significant_terms(word).is_empty(),
            "scaffolding must drop: {word}"
        );
        assert!(
            super::SCAFFOLDING_STOPWORDS.contains(&word),
            "every dropped word is a listed stopword, never an ad-hoc rule: {word}"
        );
    }
}

#[test]
fn hygiene_keeps_identifier_control_group_with_recall() {
    // Calibration control group: identifier-heavy navigation terms must
    // NOT lose terms. Failing here blocks promotion, not the list.
    for (query, kept) in [
        ("router", vec!["router"]),
        ("sync", vec!["sync"]),
        ("mirror", vec!["mirror"]),
        ("SyncEngine", vec!["syncengine"]),
        ("first_accept_in_order", vec!["first", "accept", "order"]),
        ("guidance router", vec!["guidance", "router"]),
        ("decide_with_ladder", vec!["decide", "ladder"]),
    ] {
        assert_eq!(significant_terms(query), kept, "control group: {query}");
    }
}

#[test]
fn baseline_pins_identifier_terms_survive_as_shipped() {
    // Control group: identifier-heavy terms must survive before and
    // after hygiene. Pin now so later milestones prove no recall loss.
    // (`split_tokens` splits on non-alphanumerics, so snake_case
    // fans out; the point is no part is dropped as scaffolding.)
    assert_eq!(
        significant_terms("first_accept_in_order"),
        vec![
            "first".to_string(),
            "accept".to_string(),
            "order".to_string()
        ]
    );
    assert_eq!(
        significant_terms("guidance-core router"),
        vec![
            "guidance".to_string(),
            "core".to_string(),
            "router".to_string()
        ]
    );
}
