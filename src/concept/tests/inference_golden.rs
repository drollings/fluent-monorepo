use super::*;
use fluent_rdf::parser::{Term, Triple};

fn build_triple(s: &str, p: &str, o: &str) -> Triple {
    Triple {
        subject: Term::Iri(s.to_string()),
        predicate: Term::Iri(p.to_string()),
        object: Term::Iri(o.to_string()),
    }
}

const RDFS_SUBCLASS_OF: &str = "http://www.w3.org/2000/01/rdf-schema#subClassOf";

#[test]
fn subclass_transitivity_derives_ac() {
    let ab = build_triple("Scientist", RDFS_SUBCLASS_OF, "Person");
    let bc = build_triple("Person", RDFS_SUBCLASS_OF, "Agent");
    let mut engine = InferenceEngine::new();
    engine.add_rule(InferenceRule {
        rule_type: RuleType::SubclassTransitivity,
        trigger_predicate: RDFS_SUBCLASS_OF.to_string(),
    });
    let derived = engine.infer(&[ab, bc]).unwrap();
    assert!(
        derived
            .iter()
            .any(|t| triple_subject_iri(t).as_deref() == Some("Scientist")
                && triple_object_iri(t).as_deref() == Some("Agent"))
    );
}

fn derived_pairs(derived: &[Triple]) -> Vec<(String, String)> {
    derived
        .iter()
        .map(|t| {
            (
                triple_subject_iri(t).unwrap_or_default(),
                triple_object_iri(t).unwrap_or_default(),
            )
        })
        .collect()
}

#[test]
fn acyclic_chain_derives_exact_set_in_sorted_order() {
    // A → B → C derives exactly A → C, emitted in sorted order.
    let mut engine = InferenceEngine::new();
    engine.add_rule(InferenceRule {
        rule_type: RuleType::SubclassTransitivity,
        trigger_predicate: RDFS_SUBCLASS_OF.to_string(),
    });
    let base = vec![
        build_triple("A", RDFS_SUBCLASS_OF, "B"),
        build_triple("B", RDFS_SUBCLASS_OF, "C"),
    ];
    let derived = engine.infer(&base).unwrap();
    let raw = derived_pairs(&derived);
    assert_eq!(raw, vec![("A".to_string(), "C".to_string())]);
}

#[test]
fn acyclic_diamond_derives_exact_set() {
    // D → {B, C} → A derives exactly D → A and no reflexive pair.
    let mut engine = InferenceEngine::new();
    engine.add_rule(InferenceRule {
        rule_type: RuleType::SubclassTransitivity,
        trigger_predicate: RDFS_SUBCLASS_OF.to_string(),
    });
    let base = vec![
        build_triple("B", RDFS_SUBCLASS_OF, "A"),
        build_triple("C", RDFS_SUBCLASS_OF, "A"),
        build_triple("D", RDFS_SUBCLASS_OF, "B"),
        build_triple("D", RDFS_SUBCLASS_OF, "C"),
    ];
    let derived = engine.infer(&base).unwrap();
    let raw = derived_pairs(&derived);
    assert_eq!(raw, vec![("D".to_string(), "A".to_string())]);
}

#[test]
fn cyclic_graph_derives_reflexive_pairs_only_on_cycle() {
    // X ↔ Y with Z → X: self-pairs exactly for the genuine cycle {X, Y};
    // Z → Y via transitivity; Z → Z is never emitted.
    let mut engine = InferenceEngine::new();
    engine.add_rule(InferenceRule {
        rule_type: RuleType::SubclassTransitivity,
        trigger_predicate: RDFS_SUBCLASS_OF.to_string(),
    });
    let base = vec![
        build_triple("X", RDFS_SUBCLASS_OF, "Y"),
        build_triple("Y", RDFS_SUBCLASS_OF, "X"),
        build_triple("Z", RDFS_SUBCLASS_OF, "X"),
    ];
    let derived = engine.infer(&base).unwrap();
    let raw = derived_pairs(&derived);
    assert_eq!(
        raw,
        vec![
            ("X".to_string(), "X".to_string()),
            ("Y".to_string(), "Y".to_string()),
            ("Z".to_string(), "Y".to_string()),
        ]
    );
}

#[test]
fn unsupported_rule_fails_closed_and_unruled_derives_nothing() {
    let mut engine = InferenceEngine::new();
    engine.add_rule(InferenceRule {
        rule_type: RuleType::InverseOf,
        trigger_predicate: RDFS_SUBCLASS_OF.to_string(),
    });
    let ab = build_triple("A", RDFS_SUBCLASS_OF, "B");
    assert!(matches!(
        engine.infer(&[ab]),
        Err(InferenceError::UnsupportedRule(RuleType::InverseOf))
    ));
    let bare = InferenceEngine::new();
    let ab = build_triple("A", RDFS_SUBCLASS_OF, "B");
    let bc = build_triple("B", RDFS_SUBCLASS_OF, "C");
    assert!(bare.infer(&[ab, bc]).unwrap().is_empty(), "expected empty");
}
