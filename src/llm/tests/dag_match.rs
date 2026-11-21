use super::*;
use crate::dag_match::{PlaceCandidate, PlaceNeed};
use crate::purpose::{MediaKind, PurposeGate};

fn need(slot: &str, capability: &str, kind: MediaKind) -> PlaceNeed {
    PlaceNeed {
        slot: slot.to_string(),
        capability: capability.to_string(),
        kind,
    }
}

fn candidate(name: &str, capability: &str, kind: MediaKind) -> PlaceCandidate {
    PlaceCandidate {
        name: name.to_string(),
        capability: capability.to_string(),
        kind,
        essential: false,
        depends: vec![],
    }
}

#[test]
fn cyclic_fixture_errors() {
    let gate = PurposeGate::exact();
    let needs = vec![
        need("a", "cap-a", MediaKind::Text),
        need("b", "cap-b", MediaKind::Text),
    ];
    let candidates = vec![
        PlaceCandidate {
            name: "prov-a".to_string(),
            capability: "cap-a".to_string(),
            kind: MediaKind::Text,
            essential: false,
            depends: vec!["cap-b".to_string()],
        },
        PlaceCandidate {
            name: "prov-b".to_string(),
            capability: "cap-b".to_string(),
            kind: MediaKind::Text,
            essential: false,
            depends: vec!["cap-a".to_string()],
        },
    ];
    let result = plan_matching(&needs, &candidates, &gate, &["a", "b"]);
    assert!(result.is_err(), "cycle must error, got {result:?}");
}

#[test]
fn ambiguous_fixture_reports_candidates() {
    let gate = PurposeGate::exact();
    let needs = vec![need("build", "fmt", MediaKind::Text)];
    let candidates = vec![
        candidate("fmt-a", "fmt", MediaKind::Text),
        candidate("fmt-b", "fmt", MediaKind::Text),
    ];
    let result = plan_matching(&needs, &candidates, &gate, &["build"]);
    match result {
        Err(fluent_dag::error::ResolverError::AmbiguousDependency { name, candidates }) => {
            assert_eq!(name, "fmt");
            assert_eq!(candidates.len(), 2);
        }
        other => panic!("expected ambiguity, got {other:?}"),
    }
}

#[test]
fn deterministic_reresolve_after_removal() {
    let gate = PurposeGate::exact();
    let needs = vec![need("build", "fmt", MediaKind::Text)];
    let trimmed = vec![candidate("fmt-b", "fmt", MediaKind::Text)];
    let second = plan_matching(&needs, &trimmed, &gate, &["build"]);
    assert!(second.is_ok());
    let plan = second.expect("resolves");
    assert!(plan.target_names.iter().any(|name| name == "fmt-b"));
    let again = plan_matching(&needs, &trimmed, &gate, &["build"]).expect("resolves");
    assert_eq!(plan.target_names, again.target_names);
}

#[test]
fn narrowing_loser_never_reenters() {
    let gate = PurposeGate::exact();
    let needs = vec![
        need("build", "fmt", MediaKind::Text),
        need("lint", "fmt", MediaKind::Text),
    ];
    let candidates = vec![
        PlaceCandidate {
            name: "fmt-essential".to_string(),
            capability: "fmt".to_string(),
            kind: MediaKind::Text,
            essential: true,
            depends: vec![],
        },
        candidate("fmt-plain", "fmt", MediaKind::Text),
    ];
    let plan =
        plan_matching(&needs, &candidates, &gate, &["build", "lint"]).expect("essential wins");
    assert!(plan.target_names.iter().any(|name| name == "fmt-essential"));
    assert!(!plan.target_names.iter().any(|name| name == "fmt-plain"));
}
