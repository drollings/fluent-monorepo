//! Query-seeded personalized PageRank pins (v5 §8.3 Expansion / §8.4.2).

use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[test]
fn personalized_restart_biases_to_seeds() {
    let mut graph: NodeGraph = BTreeMap::new();
    graph.insert(0, vec![1]);
    graph.insert(1, vec![2]);
    graph.insert(2, vec![]);
    let seeds: BTreeSet<i64> = [2].into_iter().collect();
    let seeded = personalized_pagerank(&graph, &seeds, PAGERANK_ITERATIONS, PAGERANK_ALPHA);
    let plain = pagerank(&graph, PAGERANK_ITERATIONS, PAGERANK_ALPHA);
    assert!(seeded[&2] >= plain[&2]);
}

#[test]
fn personalized_empty_seeds_falls_back_to_uniform() {
    let mut graph: NodeGraph = BTreeMap::new();
    graph.insert(0, vec![1]);
    graph.insert(1, vec![0]);
    let seeded = personalized_pagerank(
        &graph,
        &BTreeSet::new(),
        PAGERANK_ITERATIONS,
        PAGERANK_ALPHA,
    );
    let plain = pagerank(&graph, PAGERANK_ITERATIONS, PAGERANK_ALPHA);
    assert_eq!(seeded, plain);
}

#[test]
fn personalized_unknown_seeds_are_ignored() {
    let mut graph: NodeGraph = BTreeMap::new();
    graph.insert(0, vec![1]);
    graph.insert(1, vec![0]);
    let seeds: BTreeSet<i64> = [999].into_iter().collect();
    let seeded = personalized_pagerank(&graph, &seeds, PAGERANK_ITERATIONS, PAGERANK_ALPHA);
    let plain = pagerank(&graph, PAGERANK_ITERATIONS, PAGERANK_ALPHA);
    assert_eq!(seeded, plain);
}
