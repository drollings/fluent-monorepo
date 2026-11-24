use super::*;

#[test]
fn all_trigram_intersection_narrows_first_only() {
    let mut idx = TrigramIndex::new();
    idx.build_from_content("a.txt", "hello world");
    idx.build_from_content("b.txt", "hello there");
    // First-trigram-only matching returns both docs for "hello";
    // full intersection on a longer probe narrows to the exact doc.
    let narrow = idx.candidates_all("hello world");
    assert_eq!(narrow, vec![0]);
}

#[test]
fn all_trigram_short_query_falls_back() {
    let mut idx = TrigramIndex::new();
    idx.build_from_content("a.txt", "hello world");
    assert!(idx.candidates_all("hi").is_empty());
    assert!(idx.candidates_all("").is_empty());
}

#[test]
fn remove_doc_drops_postings() {
    let mut idx = TrigramIndex::new();
    idx.build_from_content("a.txt", "hello world");
    idx.build_from_content("b.txt", "hello world");
    assert_eq!(idx.doc_count(), 2);
    idx.remove_doc(0);
    assert_eq!(idx.doc_count(), 1);
    // No posting may reference the removed doc id.
    for tri in [0x6c6568u32] {
        for hit in idx.search_trigram(tri) {
            assert_ne!(hit.doc_id, 0);
        }
    }
}
