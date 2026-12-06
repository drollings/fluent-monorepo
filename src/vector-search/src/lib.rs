#![forbid(unsafe_code)]

//! vector-search: generic node-document store plus KNN vector search.
//!
//! Scalar kernels live in the dependency-free `vector_math` leaf crate
//! and the `crate::math` owner — import those directly. Embedding
//! math, quantization, and top-K selection compose `crate::math`.
//! No vector kernel is implemented here twice.
//!
//! Guidance-specific schema (fragment/capability/summary/answer/graph
//! tables), RRF fusion surface, and token/alias helpers live in
//! `guidance-core::query` now; this crate keeps the reusable generic
//! store, the salience math, and the vector-index harness.
//!
//! Canonical seams (one home each, never a second implementation):
//! the stateless math seam over borrowed slices versus the stateful
//! store seam over `NodeId` handles (with the generic math adapter and
//! the `NodeId`-keyed store seam over `HnswIndex` plus brute-force KNN);
//! scalar kernels in the dependency-free `vector_math` leaf; top-K in
//! `common_core::score`; reciprocal-rank fusion in `vector_search::math`.
//!
//! Canonical homes (pinned by `tests/contract_home.rs`, never duplicated):
//! the provider contract, batch shape, and storage seam in `crate::embed`;
//! scalar kernels in `vector_math`; top-K selection in
//! `common_core::score`; the content-hash key in `common_core::hash`.
//! `fluent-llm` re-exports the contract paths as documented compatibility
//! shims — new consumer code imports `vector_search::embed` directly.

// `db` (name-source FTS schema) and `vector_store` (SQLite + HNSW doc
// store) need both backends; the memory-only core stays always on.
#[cfg(all(feature = "sqlite", feature = "hnsw"))]
pub mod db;
pub mod embed;
#[cfg(feature = "hnsw")]
pub mod hnsw;
pub mod key_index;
pub mod math;
pub mod salience;
pub mod vector_index;
#[cfg(all(feature = "sqlite", feature = "hnsw"))]
pub mod vector_store;

#[cfg(feature = "sqlite")]
pub use embed::SqliteEmbeddingStore;
pub use embed::{
    BatchEmbedding, CachedEmbeddingProvider, DEFAULT_CACHE_LIMIT, EmbeddingContentKey,
    EmbeddingError, EmbeddingProvider, EmbeddingStore, MemoryEmbeddingStore, NoopEmbedding,
    check_embed_batch_output, validate_embed_batch,
};
pub use math::QuantizedEmbedding;
pub use salience::{
    NodeGraph, PAGERANK_ALPHA, PAGERANK_ITERATIONS, pagerank, personalized_pagerank,
};
#[cfg(feature = "hnsw")]
pub use vector_index::HnswVectorIndex;
pub use vector_index::{BruteForceStore, VectorStore};
#[cfg(all(feature = "sqlite", feature = "hnsw"))]
pub use vector_store::{SearchResult, VectorDbError, VectorDocStore};

#[cfg(test)]
#[path = "../tests/cleanup_baseline.rs"]
mod cleanup_baseline_tests;

// Threshold/bound constants live in the HNSW module.
#[cfg(all(test, feature = "hnsw"))]
#[path = "../tests/canonical_paths.rs"]
mod canonical_paths_tests;
