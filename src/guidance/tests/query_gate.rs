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
        fail_open: true,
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
        fail_open: true,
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
        fail_open: true,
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
        fail_open: true,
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
        fail_open: true,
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
        fail_open: true,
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
        fail_open: true,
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

#[test]
fn paraphrase_control_vetoes_floor_promotion() {
    // Calibration veto (task-value axis): a relevant answer phrased
    // without the query's surface terms is dropped by any term floor.
    // "how does sync decide reprocessing" funnels to
    // [sync, decide, reprocessing]; the paraphrase below shares none of
    // those tokens yet answers the question. Promoting a default floor
    // requires lemma-aware grounding first — until then the default
    // stays keep-all. This test pins the veto, not the aspiration.
    let gate = RecallGate {
        min_matched_terms: 1,
        vector_margin: 1.0,
        fail_open: true,
    };
    let mut candidates = HashMap::from([
        (
            "grounded".to_string(),
            candidate(
                "grounded",
                "sync decides when files reprocess",
                vec![RecallPath::Fts],
                None,
            ),
        ),
        (
            "paraphrase".to_string(),
            candidate(
                "paraphrase",
                "stale files reprocess through the loop",
                vec![RecallPath::Fts],
                None,
            ),
        ),
    ]);
    let report = apply_recall_gate(
        &mut candidates,
        &terms(&["sync", "decide", "reprocessing"]),
        &gate,
    );
    assert_eq!(
        report,
        GateReport {
            kept: 1,
            dropped: 1
        },
        "floor drops the paraphrase: promotion vetoed"
    );
    assert!(!candidates.contains_key("paraphrase"));
    assert!(candidates.contains_key("grounded"));
}

#[test]
fn precision_golden_grounded_keeps_ungrounded_drops() {
    // The promotion mapping, pinned: `scaled_min_terms` floors keep
    // term-grounded hits and drop the rest, per query length.
    for (query, grounded, ungrounded, floor) in [
        (
            vec!["router"],
            "the router resolves each request address",
            "unrelated prose here",
            1,
        ),
        (
            vec!["router", "request"],
            "the router resolves each request address",
            "router manual",
            2,
        ),
    ] {
        let gate = RecallGate {
            min_matched_terms: floor,
            vector_margin: 1.0,
            fail_open: true,
        };
        let mut candidates = HashMap::from([
            (
                "hit".to_string(),
                candidate("hit", grounded, vec![RecallPath::Fts], None),
            ),
            (
                "miss".to_string(),
                candidate("miss", ungrounded, vec![RecallPath::Fts], None),
            ),
        ]);
        let report = apply_recall_gate(&mut candidates, &terms(&query), &gate);
        assert_eq!(
            report,
            GateReport {
                kept: 1,
                dropped: 1
            },
            "query {query:?}"
        );
        assert!(candidates.contains_key("hit"), "query {query:?}");
    }
}

#[test]
fn vector_only_best_hit_never_drops_on_margin() {
    // Control group (producer self-doubt axis): the margin is measured
    // below the query's own best, so the best evidence itself always
    // survives — the margin only ever narrows stragglers. (The helper
    // seeds a 0.5 same-path evidence, so the straggler's effective best
    // is 0.5 and the 0.3 margin draws the line at 0.65.)
    let gate = RecallGate {
        min_matched_terms: 0,
        vector_margin: 0.3,
        fail_open: true,
    };
    let mut candidates = HashMap::from([
        (
            "best".to_string(),
            candidate("best", "router guide", vec![RecallPath::Vector], Some(0.95)),
        ),
        (
            "straggler".to_string(),
            candidate(
                "straggler",
                "router guide",
                vec![RecallPath::Vector],
                Some(0.2),
            ),
        ),
    ]);
    let report = apply_recall_gate(&mut candidates, &terms(&["router"]), &gate);
    assert_eq!(
        report,
        GateReport {
            kept: 1,
            dropped: 1
        }
    );
    assert!(candidates.contains_key("best"));
}

#[test]
fn default_gate_stays_fail_open() {
    assert!(RecallGate::default().fail_open);
    assert!(RecallGate::default().is_keep_all());
}

#[test]
fn strict_gate_empties_all_junk_set() {
    // Must-abstain shape: every candidate misses the term floor, so a
    // strict gate returns empty instead of invoking fail-open.
    let gate = RecallGate {
        min_matched_terms: 1,
        vector_margin: 1.0,
        fail_open: false,
    };
    let mut candidates = HashMap::from([
        (
            "a".to_string(),
            candidate("a", "unrelated struct", vec![RecallPath::Vector], Some(0.5)),
        ),
        (
            "b".to_string(),
            candidate("b", "other module", vec![RecallPath::Fts], None),
        ),
    ]);
    let report = apply_recall_gate(&mut candidates, &terms(&["router"]), &gate);
    assert_eq!(
        report,
        GateReport {
            kept: 0,
            dropped: 2
        }
    );
    assert!(candidates.is_empty());
}

#[test]
fn strict_gate_keeps_grounded_and_drops_junk() {
    let gate = RecallGate {
        min_matched_terms: 1,
        vector_margin: 1.0,
        fail_open: false,
    };
    let mut candidates = HashMap::from([
        (
            "good".to_string(),
            candidate("good", "router guide", vec![RecallPath::Fts], None),
        ),
        (
            "junk".to_string(),
            candidate(
                "junk",
                "unrelated struct",
                vec![RecallPath::Vector],
                Some(0.5),
            ),
        ),
    ]);
    let report = apply_recall_gate(&mut candidates, &terms(&["router"]), &gate);
    assert_eq!(
        report,
        GateReport {
            kept: 1,
            dropped: 1
        }
    );
    assert!(candidates.contains_key("good"));
}

#[test]
fn floor_sees_symbol_signature_doc_and_heading() {
    // Doc-grounded hit ("adds" via the doc comment, as in the
    // item-range citation test): metadata counts, so a strict gate
    // keeps it. Body-only junk with the same floor still drops.
    use crate::search_types::{CodeSymbolType, EntityMetadata};
    let gate = RecallGate {
        min_matched_terms: 1,
        vector_margin: 1.0,
        fail_open: false,
    };
    let mut grounded = candidate("good", "pub fn alpha() -> i32", vec![RecallPath::Fts], None);
    grounded.entity.metadata = Some(EntityMetadata::Code {
        symbol_type: CodeSymbolType::Function,
        symbol_name: Some("alpha".to_string()),
        scope: None,
        node_type: None,
        signature: Some("pub fn alpha() -> i32".to_string()),
        doc: Some("Adds one.".to_string()),
        modifiers: Vec::new(),
    });
    let mut candidates = HashMap::from([
        ("good".to_string(), grounded),
        (
            "junk".to_string(),
            candidate(
                "junk",
                "pub struct NoTransform",
                vec![RecallPath::Vector],
                Some(0.5),
            ),
        ),
    ]);
    let report = apply_recall_gate(&mut candidates, &terms(&["adds"]), &gate);
    assert_eq!(
        report,
        GateReport {
            kept: 1,
            dropped: 1
        }
    );
    assert!(candidates.contains_key("good"));
}
