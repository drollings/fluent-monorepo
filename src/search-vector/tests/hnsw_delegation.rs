use crate::hnsw::{default_ef, hnsw_lookup, hnsw_lookup_filtered, HnswIndex};

fn seeded_index() -> HnswIndex {
    let idx = HnswIndex::new();
    // Fixed 8-dim corpus: axis spikes plus small perturbations, so the
    // nearest set is stable and the identities below are exact.
    for i in 0..20_i64 {
        let mut vec = vec![0.01 * (i as f32); 8];
        vec[(i as usize) % 8] += 1.0;
        idx.insert(i, &vec);
    }
    idx
}

fn queries() -> Vec<Vec<f32>> {
    vec![
        vec![1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        vec![0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0],
        vec![0.125; 8],
    ]
}

#[test]
fn search_delegates_to_search_with_ef_at_default_ef() {
    let idx = seeded_index();
    for query in queries() {
        for k in [1, 3, 10] {
            assert_eq!(
                idx.search(&query, k),
                idx.search_with_ef(&query, k, default_ef(k))
            );
        }
    }
}

#[test]
fn unfiltered_search_filtered_with_ef_matches_search_with_ef() {
    let idx = seeded_index();
    for query in queries() {
        for (k, ef) in [(1, 10), (3, 24), (10, 64)] {
            assert_eq!(
                idx.search_with_ef(&query, k, ef),
                idx.search_filtered_with_ef(&query, k, ef, None),
            );
            assert_eq!(idx.search_filtered(&query, k, None), idx.search(&query, k),);
        }
    }
}

#[test]
fn empty_allow_list_recalls_nothing_in_both_shapes() {
    let idx = seeded_index();
    let query = vec![1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    assert!(idx.search_filtered(&query, 5, Some(&[])).is_empty());
    assert_eq!(
        idx.search_filtered_with_ids(&query, 5, default_ef(5), Some(&[])),
        None
    );
}

#[test]
fn search_with_ids_delegates_to_filtered_with_ids() {
    let idx = seeded_index();
    for query in queries() {
        for k in [1, 3, 10] {
            assert_eq!(
                idx.search_with_ids(&query, k),
                idx.search_filtered_with_ids(&query, k, default_ef(k), None),
            );
        }
    }
}

#[test]
fn free_lookup_fns_delegate_to_the_methods() {
    let idx = seeded_index();
    for query in queries() {
        for k in [1, 3, 10] {
            assert_eq!(hnsw_lookup(&idx, &query, k), idx.search_with_ids(&query, k));
            assert_eq!(
                hnsw_lookup_filtered(&idx, &query, k, default_ef(k), None),
                idx.search_filtered_with_ids(&query, k, default_ef(k), None),
            );
        }
    }
}

#[test]
fn malformed_probes_keep_their_documented_shapes() {
    let idx = seeded_index();
    let empty: Vec<f32> = Vec::new();
    let query = vec![1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    // Raw shapes return empty lists; generation-checked shapes return None.
    assert!(idx.search(&empty, 5).is_empty());
    assert!(idx.search(&query, 0).is_empty());
    assert_eq!(idx.search_with_ids(&empty, 5), None);
    assert_eq!(idx.search_with_ids(&query, 0), None);
    assert_eq!(hnsw_lookup(&idx, &empty, 5), None);
    assert_eq!(hnsw_lookup(&idx, &query, 0), None);

    let fresh = HnswIndex::new();
    assert!(fresh.search(&query, 5).is_empty());
    assert_eq!(fresh.search_with_ids(&query, 5), None);
    assert_eq!(hnsw_lookup(&fresh, &query, 5), None);
}
