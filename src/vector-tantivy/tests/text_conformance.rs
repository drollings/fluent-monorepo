//! Seam conformance plus tantivy-specific pins: k-cap, unparseable query,
//! and file-backed persistence across reopen.

use super::*;
use vector_seam::TextSearch;

#[test]
fn tantivy_passes_the_text_conformance_suite() {
    let index = TantivyTextIndex::open_in_ram().expect("ram index");
    vector_seam::testing::check_text_conformance(&index);
}

#[test]
fn tantivy_unparseable_query_recalls_nothing() {
    let index = TantivyTextIndex::open_in_ram().expect("ram index");
    index.index(1, "hello world");
    // Unbalanced quote: the parser rejects it; the seam degrades to empty.
    assert!(index.search("\"unbalanced", 5).is_empty());
    assert!(index.search("::: ", 5).is_empty());
}

#[test]
fn tantivy_file_index_survives_reopen() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("text.idx");
    {
        let index = TantivyTextIndex::open(&path).expect("open index");
        index.index(7, "persistence probe content");
        assert_eq!(index.len(), 1);
    }
    let reopened = TantivyTextIndex::open(&path).expect("reopen index");
    let hits = reopened.search("persistence", 5);
    assert!(!hits.is_empty());
    assert_eq!(hits[0].0, 7);
}
