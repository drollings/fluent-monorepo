//! Vector-store tests: exact cosine recall, hash verification,
//! staged-vs-drained parity, memtable semantics, dispatcher pinning,
//! and filter pushdown. Hermetic: stub vectors, no model, no network.

use super::index::SearchFilter;
use super::vectors::{Memtable, StoredVector, backfill, dispatch, search_exact, store_vectors};
use std::path::Path;

fn fixture_db(dir: &Path) {
    let root = dir.join("ws");
    std::fs::create_dir_all(&root).expect("mkdirs");
    std::fs::write(root.join("a.rs"), "fn alpha() -> u64 {\n    1\n}\n").expect("write");
    std::fs::write(root.join("b.rs"), "fn beta() -> u64 {\n    alpha()\n}\n").expect("write");
    let db = dir.join("index.db");
    let plugins = super::extract::plugins();
    let mut upserts = Vec::new();
    for rel in ["a.rs", "b.rs"] {
        let text = std::fs::read_to_string(root.join(rel)).expect("read");
        let table = super::extract::extract_file(&plugins, rel, &text)
            .expect("extract")
            .expect("claimed");
        upserts.push((rel.to_string(), table));
    }
    super::index::build_index(&db, &root, &upserts, &[]).expect("build");
}

fn read_conn(dir: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open_with_flags(
        dir.join("index.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    )
    .expect("open")
}

fn read_only(dir: &Path) -> rusqlite::Connection {
    super::index::open_readonly(&dir.join("index.db")).expect("open")
}

fn stub_embed(text: &str) -> Vec<f32> {
    let digest = common_core::hash::blake3_hex(text.as_bytes());
    let mut dims = Vec::with_capacity(8);
    for chunk in 0..8 {
        let byte = u8::from_str_radix(&digest[2 * chunk..2 * chunk + 2], 16).expect("hex");
        dims.push(f32::from(byte) / 127.5 - 1.0);
    }
    let norm: f32 = dims.iter().map(|x| x * x).sum::<f32>().sqrt();
    dims.iter().map(|x| x / norm).collect()
}

fn fragment_rows(conn: &rusqlite::Connection) -> Vec<(String, String, String)> {
    let mut statement = conn
        .prepare("SELECT id, file_path, content_text FROM fragments ORDER BY id")
        .expect("prepare");
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("query")
        .map(|row| row.expect("row"))
        .collect()
}

#[test]
fn stored_vector_recalls_itself_first_at_unity() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture_db(dir.path());
    let write = read_conn(dir.path());
    let count = backfill(&write, stub_embed).expect("backfill");
    assert_eq!(count, 2);
    let read = read_only(dir.path());
    let staged = Memtable::default();
    // Self-recall embeds the indexed content verbatim: the store
    // promises identity over what it holds, never over raw source
    // spans (denormalized names move bytes by design).
    let rows = fragment_rows(&read);
    let alpha = rows
        .iter()
        .find(|(_, path, _)| path == "a.rs")
        .expect("alpha row");
    let query = stub_embed(&alpha.2);
    let hits = search_exact(&read, &staged, &query, 10, &SearchFilter::all()).expect("search");
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].name, "alpha");
    assert!((hits[0].score - 1.0).abs() < 1e-5, "self recall is unity");
}

#[test]
fn cosine_math_matches_hand_values() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture_db(dir.path());
    let write = read_conn(dir.path());
    let rows = fragment_rows(&write);
    let stored: Vec<StoredVector> = rows
        .iter()
        .enumerate()
        .map(|(index, (id, path, content))| {
            let mut values = vec![0.0; 8];
            values[index] = 1.0;
            StoredVector {
                id: id.clone(),
                file_path: path.clone(),
                values,
                content_hash: common_core::hash::blake3_hex(content.as_bytes()),
            }
        })
        .collect();
    store_vectors(&write, &stored).expect("store");
    let read = read_only(dir.path());
    let staged = Memtable::default();
    let hits = search_exact(
        &read,
        &staged,
        &[1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        10,
        &SearchFilter::all(),
    )
    .expect("search");
    assert_eq!(hits.len(), 2);
    assert!((hits[0].score - 1.0).abs() < 1e-5);
    assert!(hits[1].score.abs() < 1e-6);
}

#[test]
fn zero_query_vector_scores_zero_without_nan() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture_db(dir.path());
    let write = read_conn(dir.path());
    backfill(&write, stub_embed).expect("backfill");
    let read = read_only(dir.path());
    let staged = Memtable::default();
    let hits = search_exact(&read, &staged, &[0.0; 8], 10, &SearchFilter::all()).expect("search");
    assert_eq!(hits.len(), 2);
    assert!(hits.iter().all(|hit| hit.score.abs() < 1e-6));
}

#[test]
fn empty_query_and_zero_limit_return_empty() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture_db(dir.path());
    let read = read_only(dir.path());
    let staged = Memtable::default();
    assert!(
        search_exact(&read, &staged, &[], 10, &SearchFilter::all())
            .expect("search")
            .is_empty()
    );
    let query = stub_embed("alpha");
    assert!(
        search_exact(&read, &staged, &query, 0, &SearchFilter::all())
            .expect("search")
            .is_empty()
    );
}

#[test]
fn search_without_vectors_table_is_empty() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture_db(dir.path());
    let read = read_only(dir.path());
    let staged = Memtable::default();
    let query = stub_embed("alpha");
    assert!(
        search_exact(&read, &staged, &query, 10, &SearchFilter::all())
            .expect("search")
            .is_empty()
    );
}

#[test]
fn dims_mismatch_fails_loud() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture_db(dir.path());
    let write = read_conn(dir.path());
    backfill(&write, stub_embed).expect("backfill");
    let read = read_only(dir.path());
    let staged = Memtable::default();
    let err = search_exact(&read, &staged, &[1.0, 2.0, 3.0], 10, &SearchFilter::all())
        .expect_err("dims must fail");
    assert!(matches!(
        err,
        super::vectors::VectorError::DimsMismatch { .. }
    ));
    let empty: Vec<StoredVector> = vec![StoredVector {
        id: "x".to_string(),
        file_path: "a.rs".to_string(),
        values: Vec::new(),
        content_hash: "h".to_string(),
    }];
    let err = store_vectors(&write, &empty).expect_err("empty vector must fail");
    assert!(matches!(err, super::vectors::VectorError::EmptyVector(_)));
}

#[test]
fn tampered_hash_drops_the_row() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture_db(dir.path());
    let write = read_conn(dir.path());
    backfill(&write, stub_embed).expect("backfill");
    write
        .execute(
            "UPDATE fragment_vectors SET content_hash = 'tampered' WHERE id LIKE 'a.rs%'",
            [],
        )
        .expect("tamper");
    let read = read_only(dir.path());
    let staged = Memtable::default();
    let query = stub_embed("fn alpha() -> u64 {\n    1\n}");
    let hits = search_exact(&read, &staged, &query, 10, &SearchFilter::all()).expect("search");
    assert!(hits.iter().all(|hit| hit.path != "a.rs"));
    assert!(hits.iter().any(|hit| hit.path == "b.rs"));
}

#[test]
fn purged_fragments_leave_no_vector_rows() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture_db(dir.path());
    let write = read_conn(dir.path());
    backfill(&write, stub_embed).expect("backfill");
    write
        .execute("DELETE FROM fragments WHERE file_path = 'b.rs'", [])
        .expect("purge");
    let read = read_only(dir.path());
    let staged = Memtable::default();
    let query = stub_embed("fn beta() -> u64 {\n    alpha()\n}");
    let hits = search_exact(&read, &staged, &query, 10, &SearchFilter::all()).expect("search");
    assert!(hits.iter().all(|hit| hit.path != "b.rs"));
}

#[test]
fn staged_and_drained_searches_agree() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture_db(dir.path());
    let write = read_conn(dir.path());
    let rows = fragment_rows(&write);
    let mut staged = Memtable::default();
    for (id, path, content) in &rows {
        staged.stage(
            id.clone(),
            path.clone(),
            stub_embed(content),
            common_core::hash::blake3_hex(content.as_bytes()),
        );
    }
    let read = read_only(dir.path());
    let query = stub_embed("fn alpha() -> u64 {\n    1\n}");
    let before = search_exact(&read, &staged, &query, 10, &SearchFilter::all()).expect("search");
    assert_eq!(before.len(), 2);
    let drained = staged.drain(&write).expect("drain");
    assert_eq!(drained, 2);
    let empty = Memtable::default();
    let after = search_exact(&read, &empty, &query, 10, &SearchFilter::all()).expect("search");
    let key = |hit: &super::vectors::VectorHit| format!("{}|{:.6}", hit.id, hit.score);
    assert_eq!(
        before.iter().map(key).collect::<Vec<_>>(),
        after.iter().map(key).collect::<Vec<_>>()
    );
}

#[test]
fn memtable_updates_and_retires() {
    let mut staged = Memtable::default();
    staged.stage(
        "id".to_string(),
        "a.rs".to_string(),
        vec![1.0, 0.0],
        "h1".to_string(),
    );
    assert_eq!(staged.len(), 1);
    staged.stage(
        "id".to_string(),
        "a.rs".to_string(),
        vec![0.0, 1.0],
        "h2".to_string(),
    );
    assert_eq!(staged.len(), 1, "same id updates in place");
    assert!(staged.retire_if_unchanged("id", "other"));
    assert_eq!(staged.len(), 1, "hash drift keeps the row");
    assert!(!staged.retire_if_unchanged("id", "h2"));
    assert_eq!(staged.len(), 0, "matching hash retires the row");
    assert!(!staged.retire_if_unchanged("missing", "h"));
}

#[test]
fn dispatch_pins_exact_at_every_scale() {
    use search_vector::hnsw::Dispatch as Shared;
    assert!(matches!(dispatch(10, false), Shared::BruteForce));
    assert!(matches!(dispatch(1_000_000, false), Shared::BruteForce));
    assert!(matches!(dispatch(1_000_000, true), Shared::BruteForce));
}

#[test]
fn vector_filter_pushdown_restricts_paths() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture_db(dir.path());
    let write = read_conn(dir.path());
    backfill(&write, stub_embed).expect("backfill");
    let read = read_only(dir.path());
    let staged = Memtable::default();
    let query = stub_embed("alpha");
    let filter = SearchFilter {
        paths: Some(vec!["b.rs".to_string()]),
    };
    let hits = search_exact(&read, &staged, &query, 10, &filter).expect("search");
    assert!(hits.iter().all(|hit| hit.path == "b.rs"));
    let none = SearchFilter {
        paths: Some(Vec::new()),
    };
    assert!(
        search_exact(&read, &staged, &query, 10, &none)
            .expect("search")
            .is_empty()
    );
}

#[test]
fn verify_lookup_pages_without_changing_results() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture_db(dir.path());
    let read = read_only(dir.path());
    let rows = fragment_rows(&read_conn(dir.path()));
    let ids: Vec<String> = rows.iter().map(|(id, _, _)| id.clone()).collect();
    assert!(ids.len() >= 2);
    let single = super::vectors::lookup_live(&read, &ids, 999).expect("single page");
    let paged = super::vectors::lookup_live(&read, &ids, 1).expect("one id per page");
    assert_eq!(single, paged);
    assert_eq!(single.len(), ids.len());
}

#[test]
fn exact_search_serves_every_page_it_verifies() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture_db(dir.path());
    let write = read_conn(dir.path());
    backfill(&write, stub_embed).expect("backfill");
    let read = read_only(dir.path());
    let staged = Memtable::default();
    let query = stub_embed("fn beta() -> u64 {\n    alpha()\n}");
    let hits = search_exact(&read, &staged, &query, 10, &SearchFilter::all()).expect("search");
    assert_eq!(hits.len(), 2);
}
