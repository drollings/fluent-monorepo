#![allow(clippy::float_cmp)]

use super::*;

fn rel(paths: &[(&str, u32)]) -> Vec<(String, u32)> {
    paths.iter().map(|(p, g)| (p.to_string(), *g)).collect()
}

#[test]
fn perfect_ranking_scores_one() {
    let m = rank_metrics(
        &["a.rs".to_string(), "b.rs".to_string()],
        &rel(&[("a.rs", 2)]),
    );
    assert_eq!(m.recall_at_1, 1.0);
    assert_eq!(m.recall_at_5, 1.0);
    assert_eq!(m.mrr, 1.0);
    assert!((m.ndcg_at_10 - 1.0).abs() < 1e-9);
}

#[test]
fn miss_scores_zero() {
    let m = rank_metrics(&["x.rs".to_string()], &rel(&[("a.rs", 2)]));
    assert_eq!(m.recall_at_10, 0.0);
    assert_eq!(m.mrr, 0.0);
    assert_eq!(m.ndcg_at_10, 0.0);
}

#[test]
fn rank_three_reciprocal() {
    let m = rank_metrics(
        &["x.rs".to_string(), "y.rs".to_string(), "a.rs".to_string()],
        &rel(&[("a.rs", 2)]),
    );
    assert_eq!(m.recall_at_1, 0.0);
    assert_eq!(m.recall_at_5, 1.0);
    assert!((m.mrr - 1.0 / 3.0).abs() < 1e-9);
}

#[test]
fn graded_ndcg_prefers_primary_first() {
    let good = rank_metrics(
        &["p.rs".to_string(), "s.rs".to_string()],
        &rel(&[("p.rs", 2), ("s.rs", 1)]),
    );
    let bad = rank_metrics(
        &["s.rs".to_string(), "p.rs".to_string()],
        &rel(&[("p.rs", 2), ("s.rs", 1)]),
    );
    assert!(good.ndcg_at_10 > bad.ndcg_at_10);
}

#[test]
fn empty_relevant_is_control_pass() {
    let m = rank_metrics(&["x.rs".to_string()], &[]);
    assert_eq!(m.recall_at_1, 1.0);
    assert_eq!(m.mrr, 1.0);
}
