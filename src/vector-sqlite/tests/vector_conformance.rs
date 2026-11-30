//! Seam conformance plus SQLite-specific pins: exact ordering, replace
//! semantics, and corrupt-row skip via raw SQL.

use super::*;
use vector_seam::VectorSearch;

#[test]
fn sqlite_passes_the_vector_conformance_suite() {
    let store = SqliteVectorStore::open_in_memory().expect("in-memory store");
    vector_seam::testing::check_vector_conformance(&store);
}

#[test]
fn sqlite_orders_by_descending_similarity() {
    let store = SqliteVectorStore::open_in_memory().expect("in-memory store");
    store.insert(1, &[1.0, 0.0]);
    store.insert(2, &[0.0, 1.0]);
    store.insert(3, &[-1.0, 0.0]);
    let ranked = store.search(&[1.0, 0.0], 3);
    assert_eq!(ranked.len(), 3);
    assert_eq!(ranked[0].0, 1);
    assert_eq!(ranked[1].0, 2, "orthogonal (0.0) outranks opposite (-1.0)");
    assert_eq!(ranked[2].0, 3);
    assert!((ranked[0].1 - 1.0).abs() < 1e-5);
}

#[test]
fn sqlite_replace_keeps_one_row_per_id() {
    let store = SqliteVectorStore::open_in_memory().expect("in-memory store");
    store.insert(1, &[1.0, 0.0]);
    store.insert(1, &[0.0, 1.0]);
    assert_eq!(store.len(), 1);
    let top = store.search(&[0.0, 1.0], 1);
    assert_eq!(top[0].0, 1);
    assert!((top[0].1 - 1.0).abs() < 1e-5, "replacement vector serves");
}

#[test]
fn sqlite_skips_corrupt_and_mismatched_rows() {
    use rusqlite::params;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("vec.sqlite");
    let store = SqliteVectorStore::open(&path).expect("file store");
    store.insert(1, &[1.0, 0.0]);
    // Corrupt blob (length % 4 != 0) and wrong-dimension blob, raw SQL.
    let raw = fluent_db::store::SqliteStore::open(&path).expect("raw store");
    raw.with_conn(|conn| {
        fluent_db::query::execute(
            conn,
            "INSERT INTO vectors (id, embedding) VALUES (?1, ?2)",
            params![2, vec![1u8, 2, 3]],
        )?;
        fluent_db::query::execute(
            conn,
            "INSERT INTO vectors (id, embedding) VALUES (?1, ?2)",
            params![3, vec![0u8; 12]],
        )?;
        Ok::<_, fluent_db::error::DbError>(())
    })
    .expect("plant corrupt rows");
    let ranked = store.search(&[1.0, 0.0], 10);
    assert_eq!(ranked.len(), 1, "only the valid row serves");
    assert_eq!(ranked[0].0, 1);
}
