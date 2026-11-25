#![allow(clippy::float_cmp)]

use super::*;
use crate::{check_tuning_artifact, filter_goldens, GoldenQuery, RelevantDoc};
use std::collections::HashMap;

fn golden(id: &str, relevant: &[(&str, u32)]) -> GoldenQuery {
    GoldenQuery {
        id: id.to_string(),
        query: "q".to_string(),
        class: "identifier".to_string(),
        kb: "k".to_string(),
        kb_kind: "code".to_string(),
        relevant: relevant
            .iter()
            .map(|(p, g)| RelevantDoc {
                path: p.to_string(),
                range: None,
                grade: *g,
            })
            .collect(),
        split: "tune".to_string(),
        control: false,
        tier: "diag".to_string(),
    }
}

#[test]
fn scores_perfect_and_miss_and_control() {
    let goldens = vec![
        golden("hit", &[("a.rs", 2)]),
        golden("miss", &[("a.rs", 2)]),
        GoldenQuery {
            relevant: vec![],
            control: true,
            ..golden("ctl", &[])
        },
    ];
    let mut retrieval = HashMap::new();
    retrieval.insert("hit".to_string(), vec!["a.rs".to_string()]);
    retrieval.insert("miss".to_string(), vec!["x.rs".to_string()]);
    retrieval.insert("ctl".to_string(), vec!["x.rs".to_string()]);
    let scores = score_queries(&goldens, &retrieval);
    assert_eq!(scores.len(), 3);
    assert_eq!(scores[0].ndcg_at_10, 1.0);
    assert_eq!(scores[0].first_hit_rank, Some(1));
    assert_eq!(scores[0].top1.as_deref(), Some("a.rs"));
    assert_eq!(scores[1].ndcg_at_10, 0.0);
    assert_eq!(scores[1].first_hit_rank, None);
    assert_eq!(scores[2].ndcg_at_10, 1.0);
}

#[test]
fn missing_retrieval_scores_zero_without_panic() {
    let scores = score_queries(&[golden("q", &[("a.rs", 2)])], &HashMap::new());
    assert_eq!(scores[0].ndcg_at_10, 0.0);
    assert_eq!(scores[0].top1, None);
}

#[test]
fn control_abstained_tracks_empty_retrieval_on_controls_only() {
    let goldens = vec![
        GoldenQuery {
            relevant: vec![],
            control: true,
            ..golden("ctl-quiet", &[])
        },
        GoldenQuery {
            relevant: vec![],
            control: true,
            ..golden("ctl-noisy", &[])
        },
        golden("normal", &[("a.rs", 2)]),
    ];
    let mut retrieval = HashMap::new();
    retrieval.insert("ctl-noisy".to_string(), vec!["junk.rs".to_string()]);
    retrieval.insert(
        "normal".to_string(),
        vec!["junk.rs".to_string(), "a.rs".to_string()],
    );
    let scores = score_queries(&goldens, &retrieval);
    // Empty control retrieval abstains; noisy control does not, while
    // the vacuous nDCG stays 1.0 for both (parallel metric, no redefine).
    assert_eq!(scores[0].control_abstained, Some(true));
    assert_eq!(scores[0].ndcg_at_10, 1.0);
    assert_eq!(scores[1].control_abstained, Some(false));
    assert_eq!(scores[1].ndcg_at_10, 1.0);
    // Non-controls carry no abstention signal.
    assert_eq!(scores[2].control_abstained, None);
}

#[test]
fn aggregate_reports_control_abstain_rate_over_controls_only() {
    let goldens = vec![
        GoldenQuery {
            relevant: vec![],
            control: true,
            ..golden("c1", &[])
        },
        GoldenQuery {
            relevant: vec![],
            control: true,
            ..golden("c2", &[])
        },
        golden("n1", &[("a.rs", 2)]),
    ];
    let mut retrieval = HashMap::new();
    retrieval.insert("c2".to_string(), vec!["junk.rs".to_string()]);
    retrieval.insert("n1".to_string(), vec!["a.rs".to_string()]);
    let scores = score_queries(&goldens, &retrieval);
    let agg = aggregate_scores(&scores);
    // One of two controls abstained; non-controls never enter the rate.
    assert_eq!(agg.get("control_abstain_rate"), Some(&0.5));
    // Existing aggregates byte-identical.
    assert_eq!(agg.get("ndcg_at_10"), Some(&1.0));
}

#[test]
fn aggregate_omits_abstain_rate_without_controls() {
    let scores = score_queries(&[golden("n1", &[("a.rs", 2)])], &HashMap::new());
    let agg = aggregate_scores(&scores);
    assert!(!agg.contains_key("control_abstain_rate"));
}

#[test]
fn aggregates_mean_over_scores() {
    let goldens = vec![golden("a", &[("x.rs", 2)]), golden("b", &[("y.rs", 2)])];
    let mut retrieval = HashMap::new();
    retrieval.insert("a".to_string(), vec!["x.rs".to_string()]);
    retrieval.insert("b".to_string(), vec!["z.rs".to_string()]);
    let agg = aggregate_scores(&score_queries(&goldens, &retrieval));
    assert!((agg["ndcg_at_10"] - 0.5).abs() < 1e-9);
    assert!((agg["mrr"] - 0.5).abs() < 1e-9);
}

#[test]
fn diff_lists_movers_first_and_collapses_unchanged() {
    let qs = |id: &str, ndcg: f64| QueryScore {
        id: id.to_string(),
        class: "c".to_string(),
        split: "tune".to_string(),
        ndcg_at_10: ndcg,
        mrr: ndcg,
        recall_at_1: 0.0,
        recall_at_5: 0.0,
        recall_at_10: 0.0,
        first_hit_rank: None,
        top1: None,
        control_abstained: None,
    };
    let before = vec![qs("up", 0.5), qs("same", 1.0), qs("gone", 0.0)];
    let after = vec![qs("up", 0.75), qs("same", 1.0), qs("new", 1.0)];
    let out = render_diff(&before, &after);
    assert!(
        out.contains("▲ up: 0.5000 -> 0.7500 (+0.2500)"),
        "got:\n{out}"
    );
    assert!(out.contains("unchanged: 1"), "got:\n{out}");
    assert!(out.contains("only in before: gone"), "got:\n{out}");
    assert!(out.contains("only in after: new"), "got:\n{out}");
}

#[test]
fn diff_reports_control_flips_alongside_movers() {
    let qs = |id: &str, ndcg: f64, abstained: Option<bool>| QueryScore {
        id: id.to_string(),
        class: "c".to_string(),
        split: "tune".to_string(),
        ndcg_at_10: ndcg,
        mrr: ndcg,
        recall_at_1: 0.0,
        recall_at_5: 0.0,
        recall_at_10: 0.0,
        first_hit_rank: None,
        top1: None,
        control_abstained: abstained,
    };
    // Same nDCG (a vacuous-control abstain flip is invisible to
    // movers by design); the flip section must still surface it.
    let before = vec![
        qs("ctl", 1.0, Some(false)),
        qs("same", 0.5, Some(true)),
        qs("plain", 0.5, None),
    ];
    let after = vec![
        qs("ctl", 1.0, Some(true)),
        qs("same", 0.5, Some(true)),
        qs("plain", 0.5, None),
    ];
    let out = render_diff(&before, &after);
    assert!(out.contains("moved queries: 0"), "got:\n{out}");
    assert!(out.contains("unchanged: 3"), "got:\n{out}");
    assert!(out.contains("control flips: 1"), "got:\n{out}");
    assert!(
        out.contains("○ ctl: abstained false -> true"),
        "got:\n{out}"
    );
}

fn tiered(id: &str, tier: &str) -> GoldenQuery {
    GoldenQuery {
        tier: tier.to_string(),
        ..golden(id, &[("a.rs", 2)])
    }
}

#[test]
fn tier_filter_seals_confirm_from_tuning() {
    // Tuning runs score the diag tier only: confirm misses never
    // appear in tuning artifacts. `all` preserves the legacy shape.
    let goldens = vec![tiered("d1", "diag"), tiered("c1", "confirm")];
    let diag = filter_goldens(&goldens, "tune", "diag");
    assert_eq!(
        diag.iter().map(|q| q.id.as_str()).collect::<Vec<_>>(),
        ["d1"]
    );
    let all = filter_goldens(&goldens, "tune", "all");
    assert_eq!(all.len(), 2);
    let confirm = filter_goldens(&goldens, "tune", "confirm");
    assert_eq!(
        confirm.iter().map(|q| q.id.as_str()).collect::<Vec<_>>(),
        ["c1"]
    );
    // Split still binds first: heldout rows never leak into tune.
    assert!(filter_goldens(&goldens, "heldout", "diag").is_empty());
}

#[test]
fn tuning_artifact_check_fails_on_confirm_leak() {
    let goldens = vec![tiered("d1", "diag"), tiered("c1", "confirm")];
    assert!(check_tuning_artifact(&["d1".to_string()], &goldens).is_ok());
    let err = check_tuning_artifact(&["d1".to_string(), "c1".to_string()], &goldens)
        .expect_err("confirm leak must fail");
    assert!(err.contains("c1"), "names the leaked id: {err}");
    // Unknown ids are not confirm labels: no false fire.
    assert!(check_tuning_artifact(&["nope".to_string()], &goldens).is_ok());
}

#[test]
fn aggregate_by_class_groups_without_touching_aggregate() {
    let goldens = vec![
        GoldenQuery {
            class: "identifier".to_string(),
            ..golden("a", &[("x.rs", 2)])
        },
        GoldenQuery {
            class: "literal".to_string(),
            ..golden("b", &[("y.rs", 2)])
        },
    ];
    let mut retrieval = HashMap::new();
    retrieval.insert("a".to_string(), vec!["x.rs".to_string()]);
    retrieval.insert("b".to_string(), vec!["z.rs".to_string()]);
    let scores = score_queries(&goldens, &retrieval);
    let by_class = aggregate_by_class(&scores);
    assert_eq!(by_class["identifier"]["ndcg_at_10"], 1.0);
    assert_eq!(by_class["literal"]["ndcg_at_10"], 0.0);
    // The aggregate rollup is byte-identical in shape.
    let agg = aggregate_scores(&scores);
    assert!((agg["ndcg_at_10"] - 0.5).abs() < 1e-9);
}
