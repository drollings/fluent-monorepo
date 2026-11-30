//! Narrow search seams behind the vector backends. Zero dependencies.
//!
//! Two seams, deliberately distinct: [`VectorSearch`] ranks caller-keyed rows
//! by geometric similarity (HNSW, IVFFlat, brute force); [`TextSearch`] ranks
//! them by lexical relevance (tantivy BM25). Callers fuse the two; neither
//! seam knows about the other, about embedders, or about runtimes.
//!
//! Shared emptiness contract (both seams): an empty query or `k == 0`
//! recalls nothing — never an error, never a panic. Dimension-mismatched
//! and corrupt rows are skipped, never served.

#![forbid(unsafe_code)]

/// Vector similarity search over caller-keyed rows (`i64` ids, e.g. SQLite
/// rowids or HNSW external ids).
///
/// Scores are cosine *similarity* (higher = nearer), best-first.
pub trait VectorSearch: Send + Sync {
    /// Insert or replace `id`'s vector. Dimension-mismatched vectors are
    /// skipped (never stored, never an error).
    fn insert(&self, id: i64, embedding: &[f32]);
    /// Ranked `(id, similarity)` pairs, best-first. Empty query or `k == 0`
    /// yields empty; mismatched/corrupt rows are skipped.
    fn search(&self, query: &[f32], k: usize) -> Vec<(i64, f32)>;
    /// Number of resident rows.
    fn len(&self) -> usize;
    /// Whether any row is resident.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Lexical text search over caller-keyed rows.
///
/// Scores are engine-native relevance (higher = better), best-first.
pub trait TextSearch: Send + Sync {
    /// Index `text` under `id`. No dedup: re-indexing appends (last-write-wins
    /// is the caller's composition, e.g. delete-then-insert).
    fn index(&self, id: i64, text: &str);
    /// Ranked `(id, relevance)` pairs, best-first. Empty/unparseable query or
    /// `k == 0` yields empty — never an error, never a panic.
    fn search(&self, query: &str, k: usize) -> Vec<(i64, f32)>;
    /// Number of indexed rows.
    fn len(&self) -> usize;
    /// Whether any row is indexed.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Conformance harness for backend implementors. Generic over the seam, so
/// every backend (HNSW, SQLite, tantivy) proves the same contracts.
/// Monomorphized only when called: zero cost to non-users.
pub mod testing {
    use super::{TextSearch, VectorSearch};

    /// Universal vector contract: emptiness rules, top-1 identity recall,
    /// best-first order, and dimension-mismatch skip (never error).
    pub fn check_vector_conformance<S: VectorSearch>(store: &S) {
        assert!(store.is_empty());
        assert!(store.search(&[1.0, 0.0], 5).is_empty());
        assert!(
            store.search(&[], 5).is_empty(),
            "empty query recalls nothing"
        );
        assert!(
            store.search(&[1.0, 0.0], 0).is_empty(),
            "k == 0 recalls nothing"
        );

        store.insert(1, &[1.0, 0.0]);
        store.insert(2, &[0.0, 1.0]);
        store.insert(3, &[-1.0, 0.0]);
        assert_eq!(store.len(), 3);

        let top = store.search(&[1.0, 0.0], 1);
        assert_eq!(top.len(), 1);
        assert_eq!(top[0].0, 1, "identical vector ranks first");
        assert!(
            (top[0].1 - 1.0).abs() < 1e-5,
            "identical vector scores ~1.0, got {}",
            top[0].1
        );

        let ranked = store.search(&[1.0, 0.0], 10);
        assert!(!ranked.is_empty() && ranked.len() <= 3);
        assert_eq!(ranked[0].0, 1);
        for w in ranked.windows(2) {
            assert!(w[0].1 >= w[1].1, "best-first order violated: {ranked:?}");
            assert!(w[0].1.is_finite() && w[1].1.is_finite());
        }

        // Dimension mismatch: skipped, never an error, top-1 unaffected.
        store.insert(4, &[1.0, 0.0, 0.0]);
        let after = store.search(&[1.0, 0.0], 10);
        assert_eq!(after[0].0, 1);
        assert!(after.iter().all(|(id, _)| *id != 4));
    }

    /// Universal text contract: emptiness rules and exact-term recall with
    /// the matching row ranked first.
    pub fn check_text_conformance<S: TextSearch>(store: &S) {
        assert!(store.is_empty());
        assert!(store.search("anything", 5).is_empty());
        assert!(
            store.search("", 5).is_empty(),
            "empty query recalls nothing"
        );
        assert!(store.search("   ", 5).is_empty());
        assert!(store.search("anything", 0).is_empty());

        store.index(1, "the quick brown fox jumps");
        store.index(2, "quantum entanglement physics experiment");
        assert_eq!(store.len(), 2);

        let hits = store.search("quick", 5);
        assert!(!hits.is_empty());
        assert_eq!(hits[0].0, 1, "exact-term row ranks first");

        let capped = store.search("quick", 1);
        assert!(capped.len() <= 1);

        assert!(
            store.search("zzzznomatchterm", 5).is_empty(),
            "unmatched query recalls nothing"
        );
    }
}
