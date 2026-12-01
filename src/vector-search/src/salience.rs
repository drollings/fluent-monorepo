//! Candidate-centrality scoring: a minimal PageRank power loop.
//!
//! Moved verbatim from `fluent-router`'s `ranking.rs`: pure graph math
//! with zero domain coupling (`i64` node keys in, normalized ranks out — no
//! ledger, no model, no prompt). The router keeps its salience policy
//! (`SalienceSignal`/`SalienceScorer`/`WEIGHTS`, the multi-key sorts with
//! id-asc tiebreaks, the provider snapshot, the model ranking call); this
//! module owns only the centrality kernel both the snapshot load and any
//! future consumer compose.

use std::collections::BTreeMap;

/// An adjacency map for the candidate-centrality graph (undirected).
pub type NodeGraph = BTreeMap<i64, Vec<i64>>;

/// Fixed iteration bound for the minimal PageRank power loop.
pub const PAGERANK_ITERATIONS: usize = 20;

/// The PageRank teleport probability.
pub const PAGERANK_ALPHA: f64 = 0.85;

/// Minimal PageRank via a fixed-iteration power loop over an undirected graph.
///
/// Deterministic in `f64` (no parallel reduction — the same graph always yields
/// the same ranks) and normalized so the top node scores `1.0`. Dangling nodes
/// (empty adjacency) redistribute their mass evenly through the teleport.
///
/// This is the minimal form of the "graph analytics — PageRank" backlog item,
/// scoped to candidate centrality. It is a small numeric routine, not a
/// general graph-analytics subsystem.
#[must_use]
pub fn pagerank(graph: &NodeGraph, iterations: usize, alpha: f64) -> BTreeMap<i64, f64> {
    let n = graph.len().max(1);
    let mut ranks: BTreeMap<i64, f64> = graph.keys().map(|&k| (k, 1.0 / n as f64)).collect();
    for _ in 0..iterations {
        let teleport = (1.0 - alpha) / n as f64;
        let mut dangling = 0.0;
        let mut out_deg: BTreeMap<i64, f64> = BTreeMap::new();
        for (&u, adj) in graph {
            if adj.is_empty() {
                dangling += ranks[&u];
            }
            out_deg.insert(u, adj.len().max(1) as f64);
        }
        let mut next: BTreeMap<i64, f64> = BTreeMap::new();
        for (&u, adj) in graph {
            let mut acc = teleport + alpha * dangling / n as f64;
            for &v in adj {
                acc += alpha * ranks[&v] / out_deg[&v];
            }
            next.insert(u, acc);
        }
        ranks = next;
    }
    let max = ranks.values().copied().fold(0.0_f64, f64::max);
    if max > 0.0 {
        for rank in ranks.values_mut() {
            *rank /= max;
        }
    }
    ranks
}

/// Query-seeded personalized PageRank over the candidate graph: the
/// teleport mass concentrates on `seeds` (hits from the winning route)
/// instead of spreading uniformly, so expansion favors the query's
/// neighborhood. Empty seeds (or seeds naming no graph node) degrade
/// to uniform [`pagerank`]; normalization (top = `1.0`) matches.
#[must_use]
pub fn personalized_pagerank(
    graph: &NodeGraph,
    seeds: &std::collections::BTreeSet<i64>,
    iterations: usize,
    alpha: f64,
) -> BTreeMap<i64, f64> {
    use std::collections::BTreeMap;
    if graph.is_empty() {
        return BTreeMap::new();
    }
    let known: Vec<i64> = seeds
        .iter()
        .filter(|s| graph.contains_key(*s))
        .copied()
        .collect();
    if known.is_empty() {
        return pagerank(graph, iterations, alpha);
    }
    let seed_mass = 1.0 / known.len() as f64;
    let mut personal: BTreeMap<i64, f64> = BTreeMap::new();
    for key in graph.keys() {
        personal.insert(*key, 0.0);
    }
    for seed in &known {
        personal.insert(*seed, seed_mass);
    }
    let n = graph.len().max(1);
    let mut ranks: BTreeMap<i64, f64> = graph.keys().map(|&k| (k, 1.0 / n as f64)).collect();
    for _ in 0..iterations {
        let mut dangling = 0.0;
        let mut out_deg: BTreeMap<i64, f64> = BTreeMap::new();
        for (&u, adj) in graph {
            if adj.is_empty() {
                dangling += ranks[&u];
            }
            out_deg.insert(u, adj.len().max(1) as f64);
        }
        let mut next: BTreeMap<i64, f64> = BTreeMap::new();
        for (&u, adj) in graph {
            let teleport_u = personal.get(&u).copied().unwrap_or(0.0);
            let mut acc = (1.0 - alpha) * teleport_u + alpha * dangling * teleport_u;
            for &v in adj {
                acc += alpha * ranks[&v] / out_deg[&v];
            }
            next.insert(u, acc);
        }
        ranks = next;
    }
    let max = ranks.values().copied().fold(0.0_f64, f64::max);
    if max > 0.0 {
        for rank in ranks.values_mut() {
            *rank /= max;
        }
    }
    ranks
}

#[cfg(test)]
#[path = "../tests/salience.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/salience_personalized.rs"]
mod salience_personalized_tests;
