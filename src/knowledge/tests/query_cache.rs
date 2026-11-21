//! Pins for `QueryCache`'s own behavior: the knowledge-specific
//! lowercase-`fnv1a64` key derivation. Eviction, expiry, stats, and clear
//! are `SqliteTtlCache` behavior, pinned once in `db/tests/cache.rs` —
//! this file does not repeat those rows.
use super::*;
use fluent_wvr_testutil::tempdir;

fn setup() -> (QueryCache, std::path::PathBuf) {
    let dir = tempdir();
    let db_path = dir.path().join("cache.db");
    let cache = QueryCache::new(&db_path, std::time::Duration::from_hours(1)).unwrap();
    (cache, dir.keep())
}

#[test]
fn key_derivation_is_case_insensitive() {
    // The wrapper's only logic: lowercase before hashing, so casing of the
    // query never affects the entry it resolves.
    let (cache, _dir) = setup();
    cache.put("What Is Panda Bear", "bears").unwrap();
    for variant in [
        "What Is Panda Bear",
        "what is panda bear",
        "WHAT IS PANDA BEAR",
        "wHaT iS pAnDa BeAr",
    ] {
        let entry = cache.get(variant).unwrap().unwrap();
        assert_eq!(entry.result_summary, "bears", "variant {variant:?}");
    }
}

#[test]
fn distinct_queries_resolve_distinct_entries() {
    // Hash separation: different queries never collide on one entry.
    let (cache, _dir) = setup();
    cache.put("first query", "one").unwrap();
    cache.put("second query", "two").unwrap();
    assert_eq!(
        cache.get("first query").unwrap().unwrap().result_summary,
        "one"
    );
    assert_eq!(
        cache.get("second query").unwrap().unwrap().result_summary,
        "two"
    );
}
