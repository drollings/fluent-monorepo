//! HNSW leg of the backend conformance suite: the cosine graph behind the
//! same [`vector_seam::VectorSearch`] contract as the SQLite backend.

use super::*;

#[test]
fn hnsw_passes_the_vector_conformance_suite() {
    let index = HnswIndex::new();
    vector_seam::testing::check_vector_conformance(&index);
}
