use super::*;
use crate::math::vec_to_bytes;

#[test]
fn empty_index_is_not_built() {
    let idx = HnswIndex::new();
    assert!(!idx.is_built());
    assert_eq!(idx.len(), 0);
    assert!(idx.search(&[1.0, 0.0], 5).is_empty(), "expected empty");
}

#[test]
fn insert_then_search_returns_nearest() {
    let idx = HnswIndex::new();
    let id_a = idx.insert(101, &[1.0, 0.0, 0.0]);
    let id_b = idx.insert(202, &[0.0, 1.0, 0.0]);
    assert_eq!(id_a, 0);
    assert_eq!(id_b, 1);
    assert!(idx.is_built());
    assert_eq!(idx.len(), 2);
    // Positional fidelity, not whole-vector equality: each returned d_id
    // resolves through the map to its caller key.
    let map = idx.id_map_snapshot();
    assert_eq!(map.len(), 2);
    assert_eq!(map[id_a], 101);
    assert_eq!(map[id_b], 202);

    let nearest = idx.search(&[1.0, 0.1, 0.0], 1);
    assert_eq!(nearest.len(), 1);
    let (external, _dist) = nearest[0];
    let node_id = idx.id_map_snapshot()[external];
    assert_eq!(node_id, 101);
}

#[test]
fn rebuild_from_round_trips() {
    let idx = HnswIndex::new();
    let rows = vec![
        (7, vec_to_bytes(&[1.0, 0.0])),
        (8, vec_to_bytes(&[0.0, 1.0])),
        (9, vec_to_bytes(&[0.8, 0.2])),
    ];
    let count = idx
        .rebuild_from(rows.into_iter(), |b| Some(crate::math::bytes_to_vec(b)))
        .unwrap();
    assert_eq!(count, 3);
    assert_eq!(idx.len(), 3);
    let map = idx.id_map_snapshot();
    assert_eq!(map.len(), 3);
    assert_eq!((map[0], map[1], map[2]), (7, 8, 9));

    let nearest = idx.search(&[1.0, 0.05], 1);
    let external = nearest[0].0;
    assert_eq!(idx.id_map_snapshot()[external], 7);
}

#[test]
fn rebuild_from_skips_bad_blobs() {
    let idx = HnswIndex::new();
    let rows = vec![
        (1, vec_to_bytes(&[1.0, 0.0])),
        (2, vec![0u8; 3]), // not a multiple of 4 -> decode None
        (3, Vec::new()),   // empty -> skipped
    ];
    let count = idx
        .rebuild_from(rows.into_iter(), crate::math::try_bytes_to_vec)
        .unwrap();
    assert_eq!(count, 3, "total rows examined");
    assert_eq!(idx.len(), 1, "only the valid blob is indexed");
    let map = idx.id_map_snapshot();
    assert_eq!(map.len(), 1);
    assert_eq!(map[0], 1);
}

#[test]
fn insert_after_rebuild_extends_id_map() {
    let idx = HnswIndex::new();
    idx.insert(1, &[1.0, 0.0]);
    idx.rebuild_from(std::iter::once((5, vec_to_bytes(&[0.0, 1.0]))), |b| {
        Some(crate::math::bytes_to_vec(b))
    })
    .unwrap();
    let map = idx.id_map_snapshot();
    assert_eq!(map.len(), 1);
    assert_eq!(map[0], 5);
    idx.insert(9, &[1.0, 0.0]);
    let map = idx.id_map_snapshot();
    assert_eq!(map.len(), 2);
    assert_eq!((map[0], map[1]), (5, 9));
    assert_eq!(idx.len(), 2);
}

#[test]
fn poisoned_hnsw_rwlock_still_serves_insert_and_search() {
    // The hnsw `RwLock` must recover from poison via
    // `common_core::sync::lock_write` / `lock_read`. A panic while holding
    // a write guard obtained via `.write().unwrap()` poisons the lock; a
    // subsequent `insert`/`search` must still work.
    let idx = HnswIndex::new();
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = idx.hnsw.write().unwrap();
        panic!("boom");
    }));
    assert!(panic.is_err(), "expected the closure to panic");
    idx.insert(101, &[1.0, 0.0, 0.0]);
    let nearest = idx.search(&[1.0, 0.1, 0.0], 1);
    assert_eq!(nearest.len(), 1);
    assert_eq!(idx.id_map_snapshot()[nearest[0].0], 101);
    assert!(idx.is_built());
    assert_eq!(idx.len(), 1);
}

#[test]
fn adaptive_hnsw_boundary_is_strict() {
    let policy = AdaptiveHnsw::default();
    assert_eq!(policy.threshold, DEFAULT_HNSW_THRESHOLD);
    assert!(!policy.should_use_built(DEFAULT_HNSW_THRESHOLD));
    assert!(policy.should_use_built(DEFAULT_HNSW_THRESHOLD + 1));
    assert!(!policy.should_use_built(0));
}

#[test]
fn adaptive_hnsw_dispatch_needs_built_and_scale() {
    let policy = AdaptiveHnsw::default();
    let t = policy.threshold;
    assert!(
        !policy.dispatch(false, t + 1),
        "unbuilt → brute force at any scale"
    );
    assert!(!policy.dispatch(false, 0));
    assert!(
        !policy.dispatch(true, t),
        "built but at/below threshold → brute force"
    );
    assert!(policy.dispatch(true, t + 1));
    // A custom threshold is honored; it is still a single source (the field).
    let custom = AdaptiveHnsw::new(10);
    assert_eq!(custom.threshold, 10);
    assert!(!custom.should_use_built(10));
    assert!(custom.should_use_built(11));
    assert!(custom.dispatch(true, 11));
}

/// The canonical HNSW vocabulary lives only in `crate::hnsw`. No second
/// home exists: the former `common_core::constants` shims are gone, so this
/// test pins the canonical values directly rather than comparing two homes.
#[test]
fn hnsw_vocabulary_is_canonical() {
    assert_eq!(DEFAULT_HNSW_THRESHOLD, 512);
    assert_eq!(MAX_KNN_CANDIDATES, 100_000);
    let p = HnswParams::default();
    assert_eq!(
        (
            p.max_nb_connection,
            p.max_layer,
            p.ef_construction,
            p.initial_capacity
        ),
        (16, 16, 200, 1024)
    );
}

#[test]
fn hnsw_lookup_unbuilt_is_none() {
    // M5.3: store-independent tests — the fallback signal contract.
    let idx = HnswIndex::new();
    assert_eq!(hnsw_lookup(&idx, &[1.0, 0.0], 5), None);
}

#[test]
fn over_cap_k_truncates_to_the_bound() {
    // The fetch cap is enforced, not merely asserted: an absurd `k`
    // never reaches the `ef` math (which would overflow) nor the
    // traversal (which would over-allocate) — results are bounded by
    // the cap on every entry shape.
    let idx = HnswIndex::new();
    for i in 0..20_i64 {
        let mut vec = vec![0.01 * (i as f32); 8];
        vec[(i as usize) % 8] += 1.0;
        idx.insert(i, &vec);
    }
    let query = vec![1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    let absurd = usize::MAX;
    let raw = idx.search(&query, absurd);
    assert_eq!(raw.len(), 20, "whole corpus, nothing more");
    assert!(
        raw.len() <= MAX_KNN_CANDIDATES,
        "raw traversal respects the fetch cap"
    );
    let resolved = idx
        .search_with_ids(&query, absurd)
        .expect("resolves through the checked core");
    assert_eq!(resolved.len(), 20);
    let filtered = idx
        .search_filtered_with_ids(&query, absurd, 64, None)
        .expect("explicit-ef path respects the cap");
    assert_eq!(filtered.len(), 20);
    assert_eq!(hnsw_lookup(&idx, &query, absurd).expect("lookup").len(), 20);
    assert_eq!(
        hnsw_lookup_filtered(&idx, &query, absurd, 64, None)
            .expect("filtered lookup")
            .len(),
        20
    );
}

#[test]
fn hnsw_lookup_empty_query_is_none() {
    // M0: an empty probe is malformed → the caller must fall back
    // (mirrors the `k == 0` arm of the lookup contract).
    let idx = HnswIndex::new();
    idx.insert(101, &[1.0, 0.0, 0.0]);
    idx.insert(202, &[0.0, 1.0, 0.0]);
    assert_eq!(hnsw_lookup(&idx, &[], 5), None);
}

#[test]
fn poisoned_hnsw_rwlock_still_serves_hnsw_lookup() {
    // M0: mirrors `poisoned_hnsw_rwlock_still_serves_insert_and_search` —
    // `hnsw_lookup` (is_built → search → id_map_snapshot) must also recover
    // via `common_core::sync::lock_read` / `lock`.
    let idx = HnswIndex::new();
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = idx.hnsw.write().unwrap();
        panic!("boom");
    }));
    assert!(panic.is_err(), "expected the closure to panic");
    idx.insert(101, &[1.0, 0.0, 0.0]);
    let hits = hnsw_lookup(&idx, &[1.0, 0.1, 0.0], 1).expect("lookup recovers after poison");
    assert_eq!(hits[0].0, 101, "caller key, not the external idx");
}

#[test]
fn hnsw_lookup_resolves_keys_with_distances() {
    let idx = HnswIndex::new();
    idx.insert(101, &[1.0, 0.0, 0.0]);
    idx.insert(202, &[0.0, 1.0, 0.0]);
    let hits = hnsw_lookup(&idx, &[1.0, 0.1, 0.0], 1).expect("built → Some");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].0, 101, "caller key, not the external idx");
    assert!(hits[0].1 >= 0.0, "cosine distance");
    // k == 0 probes nothing → caller falls back.
    assert_eq!(hnsw_lookup(&idx, &[1.0, 0.0, 0.0], 0), None);
    // k beyond len returns a nonempty subset of what exists (no padding, no
    // panic): the graph is approximate, so overfetch may resolve fewer than
    // len — but every resolved key is a caller key, never an external idx.
    let all = hnsw_lookup(&idx, &[1.0, 0.0, 0.0], 10).expect("overfetch → Some");
    assert!(!all.is_empty(), "overfetch resolves at least one neighbour");
    assert!(all.iter().all(|(key, _)| *key == 101 || *key == 202));
}

#[test]
fn default_ef_matches_historical_formula() {
    // The over-search factor (4x, floor 64) predates the seam split;
    // naming it keeps every call site on one formula.
    assert_eq!(super::default_ef(0), 64);
    assert_eq!(super::default_ef(1), 64);
    assert_eq!(super::default_ef(16), 64);
    assert_eq!(super::default_ef(17), 68);
    assert_eq!(super::default_ef(100), 400);
}

#[test]
fn search_with_ef_matches_default_search() {
    // Refactor guard: the default path delegates to the ef path.
    let idx = HnswIndex::new();
    idx.insert(1, &[1.0, 0.0, 0.0, 0.0]);
    idx.insert(2, &[0.0, 1.0, 0.0, 0.0]);
    idx.insert(3, &[0.0, 0.0, 1.0, 0.0]);
    let query = [0.9, 0.1, 0.0, 0.0];
    assert_eq!(
        idx.search(&query, 2),
        idx.search_with_ef(&query, 2, super::default_ef(2))
    );
    assert!(idx.search(&query, 0).is_empty(), "k == 0 stays empty");
    assert!(idx.search(&[], 2).is_empty(), "empty query stays empty");
}

#[test]
fn search_filtered_restricts_to_allow_list() {
    // In-filter recall: only allowed d_ids surface, even when the
    // nearest point is excluded. Post-filter, never a bypass.
    let idx = HnswIndex::new();
    idx.insert(101, &[1.0, 0.0]);
    idx.insert(202, &[0.0, 1.0]);
    idx.insert(303, &[0.9, 0.1]);
    // d_id 0 is nearest to [1,0] but excluded: d_id 2 must lead.
    let hits = idx.search_filtered(&[1.0, 0.0], 2, Some(&[1, 2]));
    assert_eq!(hits.len(), 2);
    assert!(hits.iter().all(|(d, _)| *d == 1 || *d == 2));
    assert_eq!(hits[0].0, 2);
    // Empty allow-list recalls nothing; None means unfiltered.
    assert!(idx.search_filtered(&[1.0, 0.0], 2, Some(&[])).is_empty());
    assert_eq!(
        idx.search_filtered(&[1.0, 0.0], 2, None),
        idx.search(&[1.0, 0.0], 2)
    );
    // Guards mirror `search`: empty query and k == 0 never touch the kernel.
    assert!(idx.search_filtered(&[], 2, Some(&[0])).is_empty());
    assert!(idx.search_filtered(&[1.0, 0.0], 0, Some(&[0])).is_empty());
}

#[test]
fn search_filtered_with_ids_resolves_caller_keys() {
    // Generation-checked filtered recall maps d_ids back to caller keys.
    let idx = HnswIndex::new();
    idx.insert(101, &[1.0, 0.0]);
    idx.insert(202, &[0.0, 1.0]);
    let resolved = idx
        .search_filtered_with_ids(&[1.0, 0.0], 2, super::default_ef(2), Some(&[1]))
        .expect("filtered episode resolves");
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].0, 202);
}
