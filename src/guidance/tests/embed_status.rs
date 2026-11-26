//! Stale-ready vector detection: status rows claiming `ready`
//! while their fragment rows carry no vector. The vector-less
//! commit leaves exactly this shape; the ingest warning and the
//! backfill re-embed both key off it.

use crate::query::search_db::{EmbeddingStatusRecord, GuidanceSearchDb};

fn seed_file(db: &GuidanceSearchDb, file: &str, with_vector: bool) {
    use crate::query::search_db::FileRecord;
    db.upsert_fragments(
        &FileRecord {
            id: file.to_string(),
            absolute_path: format!("/repo/{file}.rs"),
            relative_path: format!("{file}.rs"),
            root_path: String::new(),
            size_bytes: 64,
            last_modified_time: 100,
            kind: Some("code".to_string()),
            format: "rust".to_string(),
            content_hash: None,
            index_status: Some("indexed".to_string()),
            fail_count: 0,
            last_error: None,
        },
        &[crate::query::search_db::FragmentRecord {
            id: format!("{file}#frag"),
            group: None,
            file_id: file.to_string(),
            range_json: "{\"kind\":\"file\"}".to_string(),
            content_kind: "code".to_string(),
            content_text: Some(format!("pub fn probe_{file}() {{}}")),
            cjk_text: String::new(),
            symbol_type: Some("function".to_string()),
            symbol_name: Some(format!("probe_{file}")),
            scope: None,
            signature: None,
            doc: None,
            modifiers: String::new(),
            heading: None,
            heading_level: None,
            embedding: None,
        }],
        &[],
    )
    .expect("upsert file");
    if with_vector {
        // Mark the fragment vectored the way the embed pass does.
        db.store_fragment_vectors(&[(format!("{file}#frag"), vec![0.5; 8])])
            .expect("store vector");
    }
    db.replace_embedding_status(&[EmbeddingStatusRecord {
        fragment_id: format!("{file}#frag"),
        input_hash: "h".to_string(),
        embedder: "e:1".to_string(),
        status: "ready".to_string(),
        reason: String::new(),
        updated_at: 0,
    }])
    .expect("status");
}

#[test]
fn stale_ready_lists_only_vectorless_ready_files() {
    let db = GuidanceSearchDb::open_in_memory().expect("db");
    seed_file(&db, "ok", true);
    seed_file(&db, "dropped", false);
    let stale = db
        .files_with_stale_ready_vectors()
        .expect("stale scan");
    assert_eq!(stale, vec!["dropped".to_string()], "{stale:?}");
}

#[test]
fn healthy_tree_reports_no_stale_ready_files() {
    let db = GuidanceSearchDb::open_in_memory().expect("db");
    seed_file(&db, "ok", true);
    let stale = db
        .files_with_stale_ready_vectors()
        .expect("stale scan");
    assert!(stale.is_empty(), "{stale:?}");
}
