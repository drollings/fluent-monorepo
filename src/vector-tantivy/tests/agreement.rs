//! Metadata-narrows-vector agreement (the codanna `DocumentStore` shape):
//! the lexical pool filters first; vector scoring ranks only the survivors.
//! Filtering narrows, never widens, the vector pool.

use super::*;
use vector_seam::{TextSearch, VectorSearch};

/// Four rows: two about databases, two about unrelated topics. Vectors are
/// arranged so the global vector top-1 is an *unrelated* row — only the
/// text filter keeps the answer on-topic.
#[test]
fn metadata_filter_narrows_never_widens_the_vector_pool() {
    let text = TantivyTextIndex::open_in_ram().expect("ram index");
    let vecs = vector_sqlite::SqliteVectorStore::open_in_memory().expect("mem store");

    let rows: [(i64, &str, [f32; 2]); 4] = [
        (1, "sqlite vector storage engine", [0.8, 0.6]),
        (2, "sqlite query planner internals", [0.7, 0.7]),
        // Unrelated row whose vector is closest to the query.
        (3, "sourdough bread recipe hydration", [1.0, 0.0]),
        (4, "bicycle tire pressure guide", [0.0, 1.0]),
    ];
    for (id, doc, emb) in rows {
        text.index(id, doc);
        vecs.insert(id, &emb);
    }

    // Unfiltered vector search: the off-topic row wins on geometry alone.
    let query = [1.0, 0.0];
    let unfiltered = vecs.search(&query, 4);
    assert_eq!(
        unfiltered[0].0, 3,
        "geometry alone prefers the off-topic row"
    );

    // Filtered: text candidates first, vector scores only survivors.
    let narrowed: Vec<i64> = text
        .search("sqlite", 10)
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert!(!narrowed.is_empty());
    assert!(
        !narrowed.contains(&3),
        "the filter excludes the off-topic row"
    );
    let mut fused: Vec<(i64, f32)> = unfiltered
        .into_iter()
        .filter(|(id, _)| narrowed.contains(id))
        .collect();
    fused.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    assert!(!fused.is_empty());
    assert!(
        fused.len() <= narrowed.len(),
        "fusion narrows, never widens"
    );
    assert_eq!(fused[0].0, 1, "on-topic row wins once filtered");
}
