//! Persisted HNSW round-trips (included via `#[path]` forwarder from
//! `src/vector-search/src/hnsw.rs`, per repo convention). Hermetic:
//! tempdir workspaces, in-memory builds, no endpoint.

use super::*;

fn small_index() -> HnswIndex {
    let idx = HnswIndex::new();
    idx.insert(11, &[1.0, 0.0, 0.0, 0.0]);
    idx.insert(22, &[0.0, 1.0, 0.0, 0.0]);
    idx.insert(33, &[0.0, 0.0, 1.0, 0.0]);
    idx
}

fn meta_for_test() -> HnswMeta {
    HnswMeta::new(4, HnswParams::default())
}

#[test]
fn save_load_round_trip_preserves_recall() {
    // Owned persistence: reload restores the graph + id map, and the
    // reloaded index answers identically (recall equality, the only
    // invariant a nondeterministic graph build can promise).
    let dir = tempfile::tempdir().expect("tempdir");
    let idx = small_index();
    let saved = idx
        .save(dir.path(), "roundtrip")
        .expect("save works on a built index");
    assert_eq!(saved.len, 3);
    assert_eq!(saved.meta, meta_for_test());
    let reloaded = HnswIndex::load(dir.path(), &saved.basename, &meta_for_test())
        .expect("load works on a matching descriptor");
    assert_eq!(reloaded.id_map_snapshot(), vec![11, 22, 33]);
    let query = [0.9, 0.1, 0.0, 0.0];
    let before: Vec<i64> = idx
        .search_filtered_with_ids(&query, 1, default_ef(1), None)
        .expect("before resolves")
        .into_iter()
        .map(|(key, _)| key)
        .collect();
    let after: Vec<i64> = reloaded
        .search_filtered_with_ids(&query, 1, default_ef(1), None)
        .expect("after resolves")
        .into_iter()
        .map(|(key, _)| key)
        .collect();
    assert_eq!(before, vec![11]);
    assert_eq!(after, before, "reload preserves top-1");
}

#[test]
fn load_refuses_descriptor_mismatch() {
    // Fail closed: dims, params, or distance drift never loads
    // silently — the caller rebuilds instead.
    let dir = tempfile::tempdir().expect("tempdir");
    let idx = small_index();
    let saved = idx.save(dir.path(), "guarded").expect("save");
    let mut wrong_dims = meta_for_test();
    wrong_dims.dims = 999;
    assert!(HnswIndex::load(dir.path(), &saved.basename, &wrong_dims).is_err());
    let mut wrong_params = meta_for_test();
    wrong_params.params.max_nb_connection = 4;
    assert!(HnswIndex::load(dir.path(), &saved.basename, &wrong_params).is_err());
    let mut wrong_dist = meta_for_test();
    wrong_dist.dist = "dot".to_string();
    assert!(HnswIndex::load(dir.path(), &saved.basename, &wrong_dist).is_err());
}

#[test]
fn load_missing_files_errors_instead_of_panicking() {
    // Upstream asserts on missing/corrupt dumps; the seam converts
    // absence into an error before ever touching hnsw_rs.
    let dir = tempfile::tempdir().expect("tempdir");
    let result = HnswIndex::load(dir.path(), "absent", &meta_for_test());
    assert!(result.is_err(), "missing dump must be Err, never panic");
}

#[test]
fn save_unbuilt_index_refuses() {
    // Nothing to persist: fail closed instead of writing an empty dump.
    let dir = tempfile::tempdir().expect("tempdir");
    let idx = HnswIndex::new();
    assert!(idx.save(dir.path(), "empty").is_err());
}

#[test]
fn load_from_dump_installs_in_place() {
    // In-place counterpart to save/load round-trip: a live index keeps
    // its identity while the graph swaps underneath, and recall works
    // immediately after with no rebuild.
    let dir = tempfile::tempdir().expect("tempdir");
    let frozen = small_index();
    let saved = frozen.save(dir.path(), "inplace").expect("save");
    let live = HnswIndex::new();
    live.insert(999, &[0.0, 0.0, 0.0, 1.0]);
    let n = live
        .load_from_dump(dir.path(), &saved.basename, &meta_for_test())
        .expect("in-place load");
    assert_eq!(n, 3);
    assert_eq!(live.len(), 3);
    assert_eq!(live.dims(), 4);
    let query = [0.9, 0.1, 0.0, 0.0];
    let hits = live
        .search_filtered_with_ids(&query, 1, default_ef(1), None)
        .expect("resolves after install");
    assert_eq!(hits, vec![(11, hits[0].1)], "serves the loaded graph");
}
