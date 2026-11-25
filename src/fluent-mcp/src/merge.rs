//! Rank-space Reciprocal Rank Fusion over per-source hit lists.
//!
//! Scores never cross the merge: sources rank in incomparable private
//! scales, so the merge sums `1/(K + rank)` terms over within-source
//! positions, never raw magnitudes. The one-line [`rrf_term`] below
//! mirrors `search_vector::math::rrf_term` exactly; it lives here
//! (rather than importing it) because the import boundary forbids
//! `search-vector` in this crate — the same boundary-audit class as
//! the former in-crate JSON-RPC envelope. [`RRF_K`] tracks the canonical
//! constant, and the spot-check test pins the formula (M15 verdict:
//! the weight stays out — the formula is rank math, not tuning).

use crate::fanout::SourceOutcome;
use crate::taxonomy::{NodeId, ProvenanceTag};
use common_core::sort::sorted_by_vec;
use std::collections::HashMap;

/// RRF damping constant. Tracks the canonical kernel's constant; a
/// change there re-derives this value, never a re-tune here.
pub const RRF_K: f64 = 60.0;

/// Proximity weight for the node the query was asked from. Unity by
/// construction: the local index is the freshest ground truth.
pub const PROXIMITY_CURRENT: f64 = 1.0;

/// Proximity weight for dependency nodes. Confirmed by the
/// calibration sweep (battery in `tests/merge.rs`: dependency-class
/// nDCG lifts with no class regressing vs flat). Revisit trigger:
/// usage audit — real cross-node traffic showing misranked peers
/// reopens the values.
/// Node identity here means `Cargo.toml`-verified membership edges
/// (the only dependency facts the registrar trusts); the second
/// registered node will prove the peer arm.
pub const PROXIMITY_DEPENDENCY: f64 = 0.85;

/// Proximity weight for unrelated peer nodes. Confirmed alongside
/// the dependency weight by the same sweep; single-source peer
/// answers are order-invariant under it (control pinned in test).
/// Same usage-audit revisit trigger.
pub const PROXIMITY_PEER: f64 = 0.70;

/// One RRF term over a 1-based within-source position. Same math as
/// the canonical kernel, pinned by the spot-check test.
#[must_use]
pub fn rrf_term(k: f64, rank: usize) -> f64 {
    1.0 / (k + rank as f64)
}

/// Proximity weight of `node` for a query asked from `current`:
/// unity for the current node, the dependency weight for declared
/// dependency nodes, the peer weight otherwise.
#[must_use]
pub fn proximity_weight(node: &NodeId, current: &NodeId, dependencies: &[NodeId]) -> f64 {
    if node == current {
        PROXIMITY_CURRENT
    } else if dependencies.contains(node) {
        PROXIMITY_DEPENDENCY
    } else {
        PROXIMITY_PEER
    }
}

/// One merged hit: the winning payload, its rank-space composite, and
/// its end-to-end provenance. `score` is an ordinal over positions,
/// never a confidence and never comparable across merges.
#[derive(Debug, Clone, PartialEq)]
pub struct MergedHit {
    /// Stable hit id within its source node.
    pub id: String,
    /// Workspace-relative path within its source node.
    pub path: String,
    /// Summed RRF composite times the node proximity weight.
    pub score: f64,
    /// 1-based merged rank.
    pub rank: usize,
    /// Serving node + path, so agents always tell sources apart.
    pub provenance: ProvenanceTag,
}

/// Merge per-source outcomes with the default proximity prior:
/// current node unity, declared dependencies discounted, peers
/// discounted further. Abstentions contribute no postings — they
/// travel alongside via [`abstained_nodes`], never as silence.
#[must_use]
pub fn merge(
    outcomes: &[SourceOutcome],
    current: &NodeId,
    dependencies: &[NodeId],
) -> Vec<MergedHit> {
    merge_with_proximity(outcomes, &|node| {
        proximity_weight(node, current, dependencies)
    })
}

/// Merge with an explicit proximity function. The flat prior
/// (`&|_| 1.0`) is the calibration control arm: unrelated-node
/// queries must rank identically with the prior on or off.
pub fn merge_with_proximity(
    outcomes: &[SourceOutcome],
    proximity: &dyn Fn(&NodeId) -> f64,
) -> Vec<MergedHit> {
    // Summation runs in input order (fan-out delivers outcomes
    // node-sorted with hits best-first), so identical inputs sum
    // bitwise-identically and ties never flap run to run. Duplicate
    // postings for one key sum, first payload wins — the kernel's
    // contract.
    let mut fused: HashMap<(String, String), (f64, String, ProvenanceTag)> = HashMap::new();
    for outcome in outcomes {
        for (position, hit) in outcome.hits.iter().enumerate() {
            let entry = fused
                .entry((outcome.node.0.clone(), hit.id.clone()))
                .or_insert_with(|| {
                    (
                        0.0,
                        hit.path.clone(),
                        ProvenanceTag::new(outcome.node.clone(), &hit.path),
                    )
                });
            entry.0 += rrf_term(RRF_K, position + 1);
        }
    }
    let mut merged: Vec<MergedHit> = fused
        .into_iter()
        .map(|((node, id), (score, path, provenance))| MergedHit {
            id,
            path,
            score: score * proximity(&NodeId::new(&node)),
            rank: 0,
            provenance,
        })
        .collect();
    merged = sorted_by_vec(merged, |a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.provenance.node.0.cmp(&b.provenance.node.0))
            .then_with(|| a.id.cmp(&b.id))
    });
    for (position, hit) in merged.iter_mut().enumerate() {
        hit.rank = position + 1;
    }
    merged
}

/// Nodes that contributed no hits, in node-id order. The explicit
/// abstention list that rides beside every merge — an emptied source
/// is named, never dropped.
#[must_use]
pub fn abstained_nodes(outcomes: &[SourceOutcome]) -> Vec<NodeId> {
    let nodes: Vec<NodeId> = outcomes
        .iter()
        .filter(|outcome| outcome.abstained)
        .map(|outcome| outcome.node.clone())
        .collect();
    sorted_by_vec(nodes, |a, b| a.0.cmp(&b.0))
}

#[cfg(test)]
#[path = "../tests/merge.rs"]
mod tests;
