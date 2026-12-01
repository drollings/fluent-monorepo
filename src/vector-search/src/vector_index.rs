//! Test-support vector-store seam: the `VectorStore` trait and its two
//! implementations.
//!
//! `BruteForceIndex` was renamed to `BruteForceStore` to end the
//! collision with the old storage-crate math type.
//!
//! Moved verbatim from `fluent-router`'s `testing/vector_index.rs`:
//! no production caller consumes this trait (ranking/retrieval use
//! ledger-backed signals, not vectors), so it lives here as a recall harness
//! and test double — HNSW recall is measured against the byte-identical
//! brute-force ground truth, never asserted on absolute values.
//!
//! This trait is the stateful **store seam** (`insert`/`search`/`len`,
//! `NodeId`-keyed, similarity-mapped) — deliberately distinct from
//! `crate::math::VectorIndex::knn`, the stateless **math seam** (the
//! shared name was a collision; the store side is `VectorStore`). Both
//! implementations compose the shared primitives
//! (`crate::hnsw::HnswIndex` + `crate::math::knn_brute_force`)
//! instead of re-implementing top-K or cosine math — no second HNSW.

use std::sync::Mutex;

#[cfg(feature = "hnsw")]
use crate::hnsw::HnswIndex;
use fluent_types::NodeId;

pub trait VectorStore: Send + Sync {
    fn insert(&self, id: NodeId, emb: &[f32]) -> Result<(), fluent_db::error::DbError>;
    fn search(&self, query: &[f32], k: usize) -> Vec<(NodeId, f64)>;
    fn len(&self) -> usize;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Byte-identical brute-force implementation — the ground-truth recall
/// baseline for the HNSW harness.
pub struct BruteForceStore {
    entries: Mutex<Vec<(NodeId, Vec<f32>)>>,
}

impl BruteForceStore {
    pub fn new() -> Self {
        Self {
            entries: Mutex::new(Vec::new()),
        }
    }
}

impl Default for BruteForceStore {
    fn default() -> Self {
        Self::new()
    }
}

impl VectorStore for BruteForceStore {
    fn insert(&self, id: NodeId, emb: &[f32]) -> Result<(), fluent_db::error::DbError> {
        common_core::sync::lock(&self.entries).push((id, emb.to_vec()));
        Ok(())
    }
    fn search(&self, query: &[f32], k: usize) -> Vec<(NodeId, f64)> {
        let entries = common_core::sync::lock(&self.entries);
        let results = crate::math::knn_brute_force(
            query,
            entries.iter().map(|(id, e)| (*id, e.as_slice())),
            k,
        );
        crate::math::scored_hits(results, crate::math::distance_to_similarity)
            .into_iter()
            .map(|(id, similarity)| (id, f64::from(similarity)))
            .collect()
        // distance = 1 - cosine_similarity, so similarity = 1 - dist
    }
    fn len(&self) -> usize {
        common_core::sync::lock(&self.entries).len()
    }
}

/// HNSW-backed ANN index composing `crate::hnsw::HnswIndex`.
#[cfg(feature = "hnsw")]
pub struct HnswVectorIndex {
    inner: HnswIndex,
}

#[cfg(feature = "hnsw")]
impl HnswVectorIndex {
    pub fn new() -> Self {
        Self {
            inner: HnswIndex::new(),
        }
    }
    pub fn is_built(&self) -> bool {
        self.inner.is_built()
    }
}

#[cfg(feature = "hnsw")]
impl Default for HnswVectorIndex {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "hnsw")]
impl VectorStore for HnswVectorIndex {
    fn insert(&self, id: NodeId, emb: &[f32]) -> Result<(), fluent_db::error::DbError> {
        self.inner.insert(id.as_int(), emb);
        Ok(())
    }
    fn search(&self, query: &[f32], k: usize) -> Vec<(NodeId, f64)> {
        // The HNSW probe + id resolution is the shared
        // `crate::hnsw::hnsw_lookup` (`None` = no fallback here — the
        // test seam returns whatever the graph yields, empty when unbuilt).
        crate::hnsw::hnsw_lookup(&self.inner, query, k)
            .map(|resolved| {
                crate::math::scored_hits(resolved, crate::math::distance_to_similarity)
                    .into_iter()
                    .map(|(raw, similarity)| (NodeId::from_int(raw), f64::from(similarity)))
                    .collect()
            })
            .unwrap_or_default()
    }
    fn len(&self) -> usize {
        self.inner.len()
    }
}

#[cfg(test)]
#[path = "../tests/vector_index.rs"]
mod tests;
