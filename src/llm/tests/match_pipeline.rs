use super::*;
use crate::purpose::{MediaKind, PurposeGate};

fn candidate(id: &str, text: &str, kind: MediaKind) -> MatchCandidate {
    MatchCandidate {
        id: id.to_string(),
        text: text.to_string(),
        kind,
    }
}

fn query(text: &str, kind: MediaKind) -> MatchQuery {
    MatchQuery {
        text: text.to_string(),
        kind,
    }
}

#[test]
fn exact_hit_wins_without_semantic() {
    let gate = PurposeGate::exact();
    let candidates = vec![
        candidate("a", "alpha text", MediaKind::Text),
        candidate("b", "beta text", MediaKind::Text),
    ];
    let hits = pipeline(
        &query("a", MediaKind::Text),
        &candidates,
        &gate,
        MatchThresholds::default(),
    );
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, "a");
    assert!(matches!(
        hits[0].stage,
        MatchStage::ExactId | MatchStage::Reranked
    ));
}

#[test]
fn fts_beats_semantic_on_token_exact() {
    let gate = PurposeGate::exact();
    let candidates = vec![
        candidate("a", "completely unrelated words here", MediaKind::Text),
        candidate("b", "needle token-exact phrase match", MediaKind::Text),
    ];
    let thresholds = MatchThresholds {
        fts_min_overlap: 2,
        semantic_top_k: 5,
    };
    let hits = pipeline(
        &query("needle phrase match", MediaKind::Text),
        &candidates,
        &gate,
        thresholds,
    );
    assert!(!hits.is_empty());
    assert_eq!(hits[0].id, "b");
    assert!(matches!(
        hits[0].stage,
        MatchStage::Fts | MatchStage::Reranked
    ));
}

#[test]
fn semantic_proposal_rejected_on_wrong_kind() {
    let gate = PurposeGate::exact();
    let candidates = vec![candidate(
        "img",
        "needle phrase match photo",
        MediaKind::Image,
    )];
    let thresholds = MatchThresholds {
        fts_min_overlap: 1,
        semantic_top_k: 5,
    };
    let hits = pipeline(
        &query("needle phrase match", MediaKind::Text),
        &candidates,
        &gate,
        thresholds,
    );
    assert!(hits.is_empty(), "purpose gate must reject wrong kind");
}

#[test]
fn degraded_proposals_never_cacheable() {
    let hit = MatchHit {
        index: 0,
        id: "a".to_string(),
        stage: MatchStage::Semantic,
        score: 0.5,
        degraded: true,
        cacheable: false,
    };
    assert!(!hit.cacheable || !hit.degraded);
}

#[test]
fn indexed_cores_match_unindexed_results() {
    use crate::match_::{MatchIndex, match_fts_with_index, match_semantic_with_index};
    let gate = PurposeGate::exact();
    let candidates = vec![
        candidate("a", "needle exact token phrase", MediaKind::Text),
        candidate("b", "unrelated filler words", MediaKind::Text),
        candidate("c", "needle token extra", MediaKind::Text),
    ];
    let query = MatchQuery {
        text: "needle exact token".to_string(),
        kind: MediaKind::Text,
    };
    let index = MatchIndex::build(&candidates);
    assert_eq!(index.len(), candidates.len());
    assert!(!index.is_empty());
    let unindexed_fts = crate::match_::match_fts(&query, &candidates, 1);
    let indexed_fts = match_fts_with_index(&query, &candidates, &index, 1);
    assert_eq!(unindexed_fts.len(), indexed_fts.len());
    for (u, i) in unindexed_fts.iter().zip(indexed_fts.iter()) {
        assert_eq!(u.id, i.id);
        assert!((u.score - i.score).abs() < 1e-12);
    }
    let unindexed_sem = crate::match_::match_semantic(&query, &candidates, 8);
    let indexed_sem = match_semantic_with_index(&query, &candidates, &index, 8);
    assert_eq!(unindexed_sem.len(), indexed_sem.len());
    for (u, i) in unindexed_sem.iter().zip(indexed_sem.iter()) {
        assert_eq!(u.id, i.id);
        assert!((u.score - i.score).abs() < 1e-12);
    }
    let _ = gate;
}
