//! Relevance-gate tests: term grounding, vector margin, forced
//! exemption, and fail-open behavior. Included via `#[path]`
//! forwarder, per repo convention. Hermetic: hand-built candidates,
//! no storage, no model.

use super::*;
use crate::query::fusion::{RecallCandidate, RecallEvidence};
use crate::search_types::{
    Entity, EntityFragment, FileInfo, FragmentContent, FragmentSpan, RrfScore, SearchRecallTrace,
};
use std::collections::HashMap;

fn file() -> FileInfo {
    FileInfo {
        id: "f".to_string(),
        absolute_path: "/ws/f.rs".to_string(),
        relative_path: "f.rs".to_string(),
        root_path: "/ws".to_string(),
        size_bytes: 0,
        last_modified_time: 0,
        content_hash: None,
        kind: None,
        format: "rust".to_string(),
        index_status: None,
    }
}

fn candidate(
    id: &str,
    text: &str,
    sources: Vec<RecallPath>,
    vector_score: Option<f64>,
) -> RecallCandidate {
    let fragment = || EntityFragment {
        id: id.to_string(),
        group: None,
        file_id: "f".to_string(),
        range: FragmentSpan::File,
        content: FragmentContent::Text {
            text: text.to_string(),
        },
        metadata: None,
    };
    let mut evidence = vec![RecallEvidence {
        fragment: fragment(),
        path: sources[0],
        route_id: "r".to_string(),
        query: "q".to_string(),
        rank: Some(1),
        score: Some(0.5),
        forced: None,
    }];
    if sources.contains(&RecallPath::Vector) {
        evidence.push(RecallEvidence {
            fragment: fragment(),
            path: RecallPath::Vector,
            route_id: "v".to_string(),
            query: "q".to_string(),
            rank: Some(1),
            score: vector_score,
            forced: None,
        });
    }
    RecallCandidate {
        id: id.to_string(),
        entity: Entity {
            id: id.to_string(),
            file_id: "f".to_string(),
            range: FragmentSpan::File,
            content: FragmentContent::Text {
                text: text.to_string(),
            },
            metadata: None,
        },
        file: file(),
        sources,
        recall: vec![SearchRecallTrace {
            path: RecallPath::Fts,
            route_id: None,
            query: None,
            found: true,
            forced: None,
            rank: None,
            score: None,
            reason: None,
        }],
        evidence,
        score: RrfScore::new(0.0),
        rank: 0,
        forced: false,
    }
}

fn terms(words: &[&str]) -> Vec<String> {
    words.iter().map(ToString::to_string).collect()
}

#[test]
fn keep_all_default_passes_everything() {
    let gate = RecallGate::default();
    assert!(gate.is_keep_all());
    let mut candidates = HashMap::from([(
        "a".to_string(),
        candidate("a", "nothing relevant", vec![RecallPath::Fts], None),
    )]);
    let report = apply_recall_gate(&mut candidates, &terms(&["router"]), &gate);
    assert_eq!(
        report,
        GateReport {
            kept: 1,
            dropped: 0
        }
    );
    assert!(candidates.contains_key("a"));
}

#[test]
fn term_floor_drops_ungrounded_hits() {
    let gate = RecallGate {
        min_matched_terms: 2,
        vector_margin: 1.0,
    };
    let mut candidates = HashMap::from([
        (
            "hit".to_string(),
            candidate(
                "hit",
                "the router resolves each request address",
                vec![RecallPath::Fts],
                None,
            ),
        ),
        (
            "miss".to_string(),
            candidate("miss", "unrelated prose here", vec![RecallPath::Fts], None),
        ),
    ]);
    let report = apply_recall_gate(&mut candidates, &terms(&["router", "request"]), &gate);
    assert_eq!(
        report,
        GateReport {
            kept: 1,
            dropped: 1
        }
    );
    assert!(candidates.contains_key("hit"));
}

#[test]
fn vector_margin_drops_only_stragglers() {
    let gate = RecallGate {
        min_matched_terms: 0,
        vector_margin: 0.1,
    };
    let mut candidates = HashMap::from([
        (
            "near".to_string(),
            candidate("near", "router guide", vec![RecallPath::Vector], Some(0.9)),
        ),
        (
            "far".to_string(),
            candidate("far", "router guide", vec![RecallPath::Vector], Some(0.5)),
        ),
    ]);
    // min 0 keeps both on the term axis; margin drops only `far`
    // (0.5 < 0.9 - 0.1). Content matches so terms do not interfere.
    let report = apply_recall_gate(&mut candidates, &terms(&["router"]), &gate);
    assert_eq!(
        report,
        GateReport {
            kept: 1,
            dropped: 1
        }
    );
    assert!(candidates.contains_key("near"));
}

#[test]
fn forced_candidates_are_exempt() {
    let gate = RecallGate {
        min_matched_terms: 99,
        vector_margin: 0.0,
    };
    let mut forced = candidate("t", "nothing", vec![RecallPath::Fts], None);
    forced.forced = true;
    let mut candidates = HashMap::from([("t".to_string(), forced)]);
    let report = apply_recall_gate(&mut candidates, &terms(&["router"]), &gate);
    assert_eq!(
        report,
        GateReport {
            kept: 1,
            dropped: 0
        }
    );
}

#[test]
fn gate_that_would_empty_keeps_everything() {
    let gate = RecallGate {
        min_matched_terms: 99,
        vector_margin: 1.0,
    };
    let mut candidates = HashMap::from([(
        "a".to_string(),
        candidate("a", "nothing relevant", vec![RecallPath::Fts], None),
    )]);
    let report = apply_recall_gate(&mut candidates, &terms(&["router"]), &gate);
    assert_eq!(
        report,
        GateReport {
            kept: 1,
            dropped: 0
        }
    );
    assert!(candidates.contains_key("a"));
}

#[test]
fn empty_inputs_pass_through() {
    let gate = RecallGate {
        min_matched_terms: 2,
        vector_margin: 0.1,
    };
    let mut candidates = HashMap::new();
    let report = apply_recall_gate(&mut candidates, &terms(&["router"]), &gate);
    assert_eq!(
        report,
        GateReport {
            kept: 0,
            dropped: 0
        }
    );
    let mut candidates = HashMap::from([(
        "a".to_string(),
        candidate("a", "router guide", vec![RecallPath::Fts], None),
    )]);
    let report = apply_recall_gate(&mut candidates, &[], &gate);
    assert_eq!(
        report,
        GateReport {
            kept: 1,
            dropped: 0
        }
    );
}

#[test]
fn scaled_min_terms_clamps() {
    assert_eq!(scaled_min_terms(0), 0);
    assert_eq!(scaled_min_terms(1), 1);
    assert_eq!(scaled_min_terms(2), 1);
    assert_eq!(scaled_min_terms(4), 2);
    assert_eq!(scaled_min_terms(100), 3);
}

#[test]
fn substring_must_not_ground_token_gate() {
    let gate = RecallGate {
        min_matched_terms: 1,
        vector_margin: 1.0,
    };
    let mut candidates = HashMap::from([(
        "a".to_string(),
        candidate("a", "the heart of the system", vec![RecallPath::Fts], None),
    )]);
    let report = apply_recall_gate(&mut candidates, &terms(&["art"]), &gate);
    assert_eq!(
        report,
        GateReport {
            kept: 1,
            dropped: 0
        }
    );
    assert!(candidates.contains_key("a"));
}

#[test]
fn non_finite_vector_scores_are_ignored() {
    let gate = RecallGate {
        min_matched_terms: 0,
        vector_margin: 0.1,
    };
    let mut candidates = HashMap::from([
        (
            "near".to_string(),
            candidate("near", "router guide", vec![RecallPath::Vector], Some(0.9)),
        ),
        (
            "nan".to_string(),
            candidate(
                "nan",
                "router guide",
                vec![RecallPath::Vector],
                Some(f64::NAN),
            ),
        ),
    ]);
    let report = apply_recall_gate(&mut candidates, &terms(&["router"]), &gate);
    assert!(candidates.contains_key("near"));
    assert_eq!(report.kept + report.dropped, 2);
}
