#![allow(clippy::float_cmp)]

use super::*;
use crate::{GoldenQuery, RelevantDoc};
use std::collections::HashMap;

fn source() -> GoldenQuery {
    GoldenQuery {
        id: "rel-003".to_string(),
        query: "callers of render_leaderboard".to_string(),
        class: "relational".to_string(),
        kb: "monorepo".to_string(),
        kb_kind: "code".to_string(),
        relevant: vec![RelevantDoc {
            path: "src/xtask/src/main.rs".to_string(),
            range: None,
            grade: 2,
        }],
        split: "tune".to_string(),
        control: false,
        tier: "diag".to_string(),
    }
}

fn paraphrase(id: &str, query: &str) -> ParaphraseCase {
    ParaphraseCase {
        id: id.to_string(),
        source_id: "rel-003".to_string(),
        query: query.to_string(),
    }
}

fn retrieval() -> HashMap<String, Vec<String>> {
    let mut retrieval = HashMap::new();
    retrieval.insert(
        "rel-003-p1".to_string(),
        vec!["src/xtask/src/main.rs".to_string()],
    );
    retrieval.insert("rel-003-p2".to_string(), vec!["src/other.rs".to_string()]);
    retrieval
}

#[test]
fn paraphrases_score_against_source_relevant_set() {
    let reports = score_paraphrases(
        &[source()],
        &[paraphrase("rel-003-p1", "what calls X")],
        &retrieval(),
    );
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].source_id, "rel-003");
    assert_eq!(reports[0].n, 1);
    assert_eq!(reports[0].mean_ndcg, 1.0);
}

#[test]
fn paraphrase_report_is_deterministic_and_bounded() {
    let paras = vec![
        paraphrase("rel-003-p1", "what calls X"),
        paraphrase("rel-003-p2", "where is X used"),
    ];
    let first = score_paraphrases(&[source()], &paras, &retrieval());
    let second = score_paraphrases(&[source()], &paras, &retrieval());
    assert_eq!(first, second, "same inputs byte-identical outputs");
    assert_eq!(first[0].n, 2);
    assert_eq!(first[0].min_ndcg, 0.0);
    assert_eq!(first[0].max_ndcg, 1.0);
    assert!((first[0].spread - 1.0).abs() < 1e-9);
}

#[test]
fn paraphrase_output_never_merges_into_goldens() {
    // The battery is scored, never merged: every reported case id
    // is a paraphrase id, and unknown sources are dropped loudly
    // (empty report), never silently attributed.
    let reports = score_paraphrases(
        &[source()],
        &[paraphrase("rel-003-p1", "what calls X")],
        &retrieval(),
    );
    assert!(reports.iter().all(|r| r.source_id == "rel-003"));
    assert!(reports[0].cases.iter().all(|c| c.id != "rel-003"));
    let orphan = score_paraphrases(
        &[source()],
        &[ParaphraseCase {
            id: "x-p1".to_string(),
            source_id: "nope".to_string(),
            query: "q".to_string(),
        }],
        &retrieval(),
    );
    assert!(orphan.is_empty(), "unknown source drops, never attributes");
}
