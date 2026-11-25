#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::fanout::{fan_out, FanoutBudgets, SourceOutcome};
use crate::registry::SourceRegistry;
use crate::source::{EmptySource, InMemorySource, RankedHit};
use crate::taxonomy::{NodeId, Scope, SourceDescriptor};
use std::sync::Arc;
use std::time::Duration;

fn descriptor(node: &str) -> SourceDescriptor {
    SourceDescriptor::new(NodeId::new(node), "src", vec!["code".to_string()]).expect("descriptor")
}

fn ranked(node: &str, ids: &[(&str, &str, f64)]) -> Vec<RankedHit> {
    ids.iter()
        .enumerate()
        .map(|(i, (id, path, score))| RankedHit::new(&NodeId::new(node), id, path, i + 1, *score))
        .collect()
}

fn outcome(node: &str, ids: &[(&str, &str, f64)]) -> SourceOutcome {
    let hits = ranked(node, ids);
    let abstained = hits.is_empty();
    SourceOutcome {
        node: NodeId::new(node),
        hits,
        abstained,
        truncated: false,
        error: None,
    }
}

fn current() -> NodeId {
    NodeId::new("a")
}

#[test]
fn rrf_term_matches_canonical_formula() {
    assert!((RRF_K - 60.0).abs() < f64::EPSILON);
    assert!((rrf_term(60.0, 1) - 1.0 / 61.0).abs() < 1e-12);
    assert!((rrf_term(60.0, 2) - 1.0 / 62.0).abs() < 1e-12);
}

#[test]
fn merge_ignores_raw_scores_rank_order_wins() {
    // Same ranks, wildly different private scales: the merged order
    // must be identical — scores never cross the merge.
    let huge = vec![
        outcome(
            "a",
            &[("a1", "src/a1.rs", 9999.0), ("a2", "src/a2.rs", 8888.0)],
        ),
        outcome("b", &[("b1", "src/b1.rs", 7777.0)]),
    ];
    let tiny = vec![
        outcome(
            "a",
            &[("a1", "src/a1.rs", 0.0001), ("a2", "src/a2.rs", 0.0002)],
        ),
        outcome("b", &[("b1", "src/b1.rs", 0.0003)]),
    ];
    let merged_huge = merge(&huge, &current(), &[]);
    let merged_tiny = merge(&tiny, &current(), &[]);
    let order_huge: Vec<&str> = merged_huge.iter().map(|h| h.id.as_str()).collect();
    let order_tiny: Vec<&str> = merged_tiny.iter().map(|h| h.id.as_str()).collect();
    assert_eq!(order_huge, order_tiny);
    // Rank 1 of the current node outranks rank 1 of a peer, whatever
    // the raw numbers claimed.
    assert_eq!(order_huge, vec!["a1", "a2", "b1"]);
}

#[test]
fn merge_proximity_applies_without_disturbing_within_source_order() {
    // Within one source the position order is preserved; the peer
    // prior only discounts across nodes.
    let outcomes = vec![
        outcome("a", &[("a1", "src/a1.rs", 0.1), ("a2", "src/a2.rs", 0.2)]),
        outcome("b", &[("b1", "src/b1.rs", 0.3)]),
    ];
    let merged = merge(&outcomes, &current(), &[]);
    let order: Vec<&str> = merged.iter().map(|h| h.id.as_str()).collect();
    assert_eq!(order, vec!["a1", "a2", "b1"]);
    assert_eq!(merged[0].rank, 1);
    assert_eq!(merged[1].rank, 2);
    assert_eq!(merged[2].rank, 3);
}

#[test]
fn merge_proximity_and_flat_disagree_as_documented() {
    // Dependency rank 1 vs peer rank 1: the provisional prior keeps
    // the dependency first; the flat prior (the M8 control arm) ties
    // and falls to node order, ranking the peer first.
    let outcomes = vec![
        outcome("d", &[("d1", "src/d.rs", 0.4)]),
        outcome("c", &[("c1", "src/c1.rs", 0.4)]),
    ];
    let with_prior = merge(&outcomes, &current(), &[NodeId::new("d")]);
    assert_eq!(with_prior[0].id, "d1");
    assert_eq!(with_prior[1].id, "c1");

    let flat = merge_with_proximity(&outcomes, &|_| 1.0);
    assert_eq!(flat[0].id, "c1");
    assert_eq!(flat[1].id, "d1");
}

#[test]
fn merge_dependency_weight_sits_between_current_and_peer() {
    const {
        assert!(PROXIMITY_CURRENT > PROXIMITY_DEPENDENCY);
        assert!(PROXIMITY_DEPENDENCY > PROXIMITY_PEER);
    }
    let outcomes = vec![
        outcome("peer", &[("p1", "src/p.rs", 0.1)]),
        outcome("dep", &[("d1", "src/d.rs", 0.1)]),
    ];
    let merged = merge(&outcomes, &current(), &[NodeId::new("dep")]);
    let order: Vec<&str> = merged.iter().map(|h| h.id.as_str()).collect();
    assert_eq!(order, vec!["d1", "p1"]);
}

#[test]
fn merge_tie_break_is_deterministic_across_runs() {
    // Identical positions under a flat prior: node-lexicographic
    // order decides, identically every run.
    let outcomes = vec![
        outcome("b", &[("x", "src/x.rs", 0.9)]),
        outcome("a", &[("x", "src/x.rs", 0.1)]),
    ];
    let first = merge_with_proximity(&outcomes, &|_| 1.0);
    let second = merge_with_proximity(&outcomes, &|_| 1.0);
    assert_eq!(first, second);
    assert_eq!(first[0].provenance.node.0, "a");
    assert_eq!(first[1].provenance.node.0, "b");
}

#[test]
fn merge_attaches_provenance_to_every_hit() {
    let outcomes = vec![
        outcome("a", &[("a1", "src/a1.rs", 0.9)]),
        outcome("b", &[("b1", "src/b1.rs", 0.9)]),
    ];
    let merged = merge(&outcomes, &current(), &[]);
    assert_eq!(merged.len(), 2);
    for hit in &merged {
        assert_eq!(hit.provenance.source_path, hit.path);
        assert!(!hit.provenance.node.0.is_empty());
    }
    let by_id: std::collections::HashMap<&str, &str> = merged
        .iter()
        .map(|h| (h.id.as_str(), h.provenance.node.0.as_str()))
        .collect();
    assert_eq!(by_id["a1"], "a");
    assert_eq!(by_id["b1"], "b");
}

#[test]
fn merge_empty_outcomes_yield_no_hits_abstentions_travel() {
    let outcomes = vec![outcome("a", &[]), outcome("b", &[])];
    assert!(merge(&outcomes, &current(), &[]).is_empty());
    assert_eq!(
        abstained_nodes(&outcomes),
        vec![NodeId::new("a"), NodeId::new("b")]
    );
}

#[test]
fn merge_sums_duplicate_ids_within_one_source() {
    // Kernel semantics: two recalls of one id sum their terms, and
    // the first payload wins.
    let outcomes = vec![outcome(
        "a",
        &[("dup", "src/d.rs", 0.9), ("dup", "src/d.rs", 0.1)],
    )];
    let merged = merge(&outcomes, &current(), &[]);
    assert_eq!(merged.len(), 1);
    let expected = (rrf_term(RRF_K, 1) + rrf_term(RRF_K, 2)) * PROXIMITY_CURRENT;
    assert!((merged[0].score - expected).abs() < 1e-12);
}

#[tokio::test]
async fn fanout_then_merge_is_end_to_end_deterministic() {
    let registry = SourceRegistry::new();
    registry
        .register(Arc::new(InMemorySource::new(
            descriptor("b"),
            ranked("b", &[("b1", "src/b1.rs", 0.9)]),
        )))
        .expect("register b");
    registry
        .register(Arc::new(EmptySource::new(descriptor("c"))))
        .expect("register c");
    registry
        .register(Arc::new(InMemorySource::new(
            descriptor("a"),
            ranked("a", &[("a1", "src/a1.rs", 0.9), ("a2", "src/a2.rs", 0.8)]),
        )))
        .expect("register a");
    let budgets = FanoutBudgets::new(10, Duration::from_secs(5));

    let run = || async {
        let outcomes = fan_out(&registry, &Scope::all(), "q", &budgets)
            .await
            .expect("fan-out");
        merge(&outcomes, &current(), &[])
    };
    let first = run().await;
    let second = run().await;
    assert_eq!(first, second);
    let order: Vec<&str> = first.iter().map(|h| h.id.as_str()).collect();
    assert_eq!(order, vec!["a1", "a2", "b1"]);
    assert_eq!(
        abstained_nodes(
            &fan_out(&registry, &Scope::all(), "q", &budgets)
                .await
                .expect("fan-out")
        ),
        vec![NodeId::new("c")]
    );
}

// ── M8 calibration: node-proximity prior sweep ──

/// Binary-relevance nDCG@k for a single-golden query: the golden hit
/// counts 1 at whatever position it lands, ideal is first. Crisp
/// enough to separate priors, smooth enough to rank them.
fn ndcg_at(golden_id: &str, merged: &[MergedHit], k: usize) -> f64 {
    let mut dcg = 0.0;
    for (position, hit) in merged.iter().take(k).enumerate() {
        if hit.id == golden_id {
            dcg += 1.0 / ((position + 2) as f64).log2();
        }
    }
    dcg / 2.0f64.log2()
}

fn proximity_fn<'a>(
    current: &'a NodeId,
    dependencies: &'a [NodeId],
    weights: (f64, f64, f64),
) -> impl Fn(&NodeId) -> f64 + 'a {
    move |node| {
        if node == current {
            weights.0
        } else if dependencies.contains(node) {
            weights.1
        } else {
            weights.2
        }
    }
}

#[test]
fn single_source_answers_are_prior_invariant() {
    // Control group (kill: any movement): a lone source's answer is
    // scaled by one positive constant, so its internal order cannot
    // move under any prior. This pins the multiplicative mechanism —
    // an additive bias would fail here.
    let current = NodeId::new("m");
    let peer_only = vec![outcome(
        "a",
        &[("p1", "src/p1.rs", 0.9), ("p2", "src/p2.rs", 0.1)],
    )];
    let dep_only = vec![outcome(
        "z",
        &[("d1", "src/d1.rs", 0.9), ("d2", "src/d2.rs", 0.1)],
    )];
    for weights in [
        (1.0, 1.0, 1.0),
        (PROXIMITY_CURRENT, PROXIMITY_DEPENDENCY, PROXIMITY_PEER),
        (1.0, 0.95, 0.9),
        (1.0, 0.5, 0.5),
    ] {
        let flat_peer = merge_with_proximity(&peer_only, &|_| 1.0);
        let weighed_peer = merge_with_proximity(
            &peer_only,
            &proximity_fn(&current, &[NodeId::new("z")], weights),
        );
        assert_eq!(
            ids(&flat_peer),
            ids(&weighed_peer),
            "peer-only order moves under {weights:?}"
        );
        let flat_dep = merge_with_proximity(&dep_only, &|_| 1.0);
        let weighed_dep = merge_with_proximity(
            &dep_only,
            &proximity_fn(&current, &[NodeId::new("z")], weights),
        );
        assert_eq!(
            ids(&flat_dep),
            ids(&weighed_dep),
            "dep-only order moves under {weights:?}"
        );
    }
    // Current-only answers are score-identical too (unity weight).
    let current_only = vec![outcome("m", &[("c1", "src/c1.rs", 0.9)])];
    let flat = merge_with_proximity(&current_only, &|_| 1.0);
    let weighed = merge(&current_only, &current, &[NodeId::new("z")]);
    assert_eq!(flat, weighed);
}

fn ids(merged: &[MergedHit]) -> Vec<&str> {
    merged.iter().map(|hit| hit.id.as_str()).collect()
}

/// One calibration query: mixed per-source hits plus the golden id
/// that a correct prior ranks first.
struct CalibrationQuery {
    class: &'static str,
    golden: &'static str,
    outcomes: Vec<SourceOutcome>,
}

fn calibration_battery() -> Vec<CalibrationQuery> {
    // Node ids are chosen so flat ties fall AWAY from the golden:
    // current "m" loses lex ties to dep "a"; dep "z" loses lex ties
    // to peer "a". A prior that cannot beat a coin-flip tie-break
    // earns nothing.
    vec![
        CalibrationQuery {
            class: "current",
            golden: "c1",
            outcomes: vec![
                outcome("m", &[("c1", "src/c1.rs", 0.9)]),
                outcome("a", &[("d1", "src/d1.rs", 0.9)]),
                outcome("z", &[("p1", "src/p1.rs", 0.9)]),
            ],
        },
        CalibrationQuery {
            class: "current",
            golden: "c3",
            outcomes: vec![
                outcome(
                    "m",
                    &[
                        ("f1", "src/f1.rs", 0.9),
                        ("f2", "src/f2.rs", 0.8),
                        ("c3", "src/c3.rs", 0.7),
                    ],
                ),
                outcome("z", &[("p1", "src/p1.rs", 0.9)]),
            ],
        },
        CalibrationQuery {
            class: "dependency",
            golden: "d1",
            outcomes: vec![
                outcome("z", &[("d1", "src/d1.rs", 0.9)]),
                outcome("a", &[("p1", "src/p1.rs", 0.9)]),
                outcome("m", &[("c9", "src/c9.rs", 0.1)]),
            ],
        },
        CalibrationQuery {
            class: "dependency",
            golden: "d3",
            outcomes: vec![
                outcome(
                    "z",
                    &[
                        ("f1", "src/f1.rs", 0.9),
                        ("f2", "src/f2.rs", 0.8),
                        ("d3", "src/d3.rs", 0.7),
                    ],
                ),
                outcome("a", &[("p1", "src/p1.rs", 0.9)]),
            ],
        },
    ]
}

fn per_class_ndcg(
    battery: &[CalibrationQuery],
    current: &NodeId,
    dependencies: &[NodeId],
    weights: (f64, f64, f64),
) -> Vec<(&'static str, f64)> {
    let mut by_class: std::collections::HashMap<&'static str, Vec<f64>> =
        std::collections::HashMap::new();
    for query in battery {
        let merged = merge_with_proximity(
            &query.outcomes,
            &proximity_fn(current, dependencies, weights),
        );
        by_class
            .entry(query.class)
            .or_default()
            .push(ndcg_at(query.golden, &merged, 5));
    }
    let mut table: Vec<(&'static str, f64)> = by_class
        .into_iter()
        .map(|(class, scores)| (class, scores.iter().sum::<f64>() / scores.len() as f64))
        .collect();
    table.sort_by(|a, b| a.0.cmp(b.0));
    table
}

#[test]
fn prior_sweep_confirms_or_replaces_provisional_weights() {
    // Calibration pin: recompute the sweep from scratch and require
    // the shipped constants to be its winner. Decision rule, stated
    // upfront: controls (above) must hold — they do by mechanism;
    // among candidates, adopt one that regresses no class vs flat
    // and lifts current/dependency; a flat win would be recorded as
    // the honorable outcome instead (constants set to unity).
    let battery = calibration_battery();
    let current = NodeId::new("m");
    let dependencies = vec![NodeId::new("z")];
    let candidates = [
        ("flat", (1.0, 1.0, 1.0)),
        (
            "provisional",
            (PROXIMITY_CURRENT, PROXIMITY_DEPENDENCY, PROXIMITY_PEER),
        ),
        ("near-flat", (1.0, 0.99, 0.99)),
        ("steep", (1.0, 0.7, 0.5)),
        ("weak", (1.0, 0.5, 0.5)),
    ];
    let mut tables = Vec::new();
    for (name, weights) in candidates {
        let table = per_class_ndcg(&battery, &current, &dependencies, weights);
        eprintln!("CALIBRATION prior {name} {weights:?} per-class: {table:?}");
        tables.push((name, weights, table));
    }
    let flat = &tables[0].2;
    // No class may regress vs flat; among survivors the winner
    // maximizes the dependency-class nDCG, then current-class.
    // Ties keep the earlier-listed (milder) candidate: the
    // provisional values are listed first deliberately, so a
    // dead-heat confirms rather than replaces them (minimal
    // perturbation — a steeper discount needs its own lift to
    // justify the extra peer risk).
    let mut best: Option<(&str, (f64, f64, f64))> = None;
    let mut best_key = (false, 0.0, 0.0);
    for (name, weights, table) in &tables {
        if table
            .iter()
            .zip(flat.iter())
            .any(|((_, got), (_, base))| got < base)
        {
            continue;
        }
        let dep = table
            .iter()
            .find(|(c, _)| *c == "dependency")
            .map_or(0.0, |(_, v)| *v);
        let cur = table
            .iter()
            .find(|(c, _)| *c == "current")
            .map_or(0.0, |(_, v)| *v);
        if (true, dep, cur) > best_key {
            best_key = (true, dep, cur);
            best = Some((*name, *weights));
        }
    }
    let (winner_name, winner) =
        best.expect("some candidate survives no-regression (flat always does)");
    eprintln!("CALIBRATION prior winner: {winner_name} {winner:?}");
    assert_eq!(
        (PROXIMITY_CURRENT, PROXIMITY_DEPENDENCY, PROXIMITY_PEER),
        winner,
        "shipped weights must be the measured winner (currently {winner_name})"
    );
    // The built-in `merge` must agree with the winning weights.
    for query in &battery {
        let builtin = merge(&query.outcomes, &current, &dependencies);
        let swept = merge_with_proximity(
            &query.outcomes,
            &proximity_fn(&current, &dependencies, winner),
        );
        assert_eq!(
            ids(&builtin),
            ids(&swept),
            "merge() drifts from calibrated weights"
        );
    }
}
