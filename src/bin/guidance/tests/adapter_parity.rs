//! Adapter parity: the node serves what the shared core recalls —
//! same order, same abstention — through both the trait path and the
//! federation (`Server`) path.
//!
//! Included via `#[path]` forwarder in `adapter.rs`.

use super::*;
use guidance_core::query::db_storage::GuidanceDbStorage;
use guidance_core::query::hybrid::plan_from_query;
use guidance_core::query::ingest::ingest_text_file;
use guidance_core::query::recall::{RecallPolicy, SearchMode, run_recall_with_policy};
use guidance_core::query::search_db::GuidanceSearchDb;
use guidance_core::search_types::FileInfo;
use std::sync::Arc;

fn file_info(id: &str, absolute: &std::path::Path, relative: &str) -> FileInfo {
    FileInfo {
        id: id.to_string(),
        absolute_path: absolute.to_string_lossy().into_owned(),
        relative_path: relative.to_string(),
        root_path: String::new(),
        size_bytes: 128,
        last_modified_time: 100,
        content_hash: None,
        kind: Some(guidance_core::search_types::FileKind::Code),
        format: "rust".to_string(),
        index_status: None,
    }
}

fn seed_pair(db: &GuidanceSearchDb, dir: &std::path::Path) {
    let alpha = dir.join("alpha.rs");
    std::fs::write(&alpha, "pub fn parity_adapter_zebra() -> u64 {\n    1\n}\n").expect("write");
    ingest_text_file(
        db,
        &file_info("alpha", &alpha, "alpha.rs"),
        "pub fn parity_adapter_zebra() -> u64 {\n    1\n}\n",
        None,
        None,
    )
    .expect("ingest alpha");
    let beta = dir.join("beta.rs");
    std::fs::write(&beta, "pub fn parity_adapter_quail() -> u64 {\n    2\n}\n").expect("write");
    ingest_text_file(
        db,
        &file_info("beta", &beta, "beta.rs"),
        "pub fn parity_adapter_quail() -> u64 {\n    2\n}\n",
        None,
        None,
    )
    .expect("ingest beta");
}

/// Direct core recall for one fused query: the legacy path the
/// adapter must match (planner → fused plan → shared policy → core).
fn direct_ids(db: &GuidanceSearchDb, query: &str, limit: usize) -> Vec<String> {
    let storage = GuidanceDbStorage::new(db);
    let planned = QueryPlanner::plan(query, false);
    let plan = plan_from_query(query, &planned, limit);
    let policy = RecallPolicy::for_surface(&plan, SearchMode::Fuse);
    run_recall_with_policy(&plan, &storage, None, None, policy)
        .map(|output| output.hits.into_iter().map(|hit| hit.entity.id).collect())
        .unwrap_or_default()
}

#[test]
fn adapter_fused_search_matches_direct_recall_order() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join(".guidance-context.json"), "{}").expect("shadow config");
    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    seed_pair(&db, dir.path());
    let node = GuidanceNode::bound(db.clone(), Some(dir.path().to_path_buf()), "parity-node")
        .expect("bound");

    let query = "parity_adapter_zebra";
    let direct = direct_ids(&db, query, 10);
    assert!(!direct.is_empty(), "fixture must recall");
    let via_adapter: Vec<String> = node
        .search(query, 10)
        .expect("adapter search")
        .into_iter()
        .map(|hit| hit.id)
        .collect();
    assert_eq!(via_adapter, direct, "adapter order == core order");
}

#[test]
fn adapter_abstains_where_the_core_abstains() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join(".guidance-context.json"), "{}").expect("shadow config");
    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    seed_pair(&db, dir.path());
    let node = GuidanceNode::bound(db.clone(), Some(dir.path().to_path_buf()), "parity-node")
        .expect("bound");

    let query = "xyzzy-no-such-symbol-qqq";
    assert!(direct_ids(&db, query, 10).is_empty(), "core abstains");
    assert!(
        node.search(query, 10).expect("adapter").is_empty(),
        "adapter abstains too"
    );
}

#[test]
fn blank_queries_abstain_without_touching_the_index() {
    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    let node = GuidanceNode::bound(db, None, "blank-node").expect("bound");
    for query in ["", "   "] {
        assert!(
            node.search(query, 10).expect("blank abstains").is_empty(),
            "blank query serves nothing: {query:?}"
        );
    }
}

#[test]
fn fused_search_without_embedder_degrades_never_declines() {
    // Fused mode without a backend degrades (vector arm absent);
    // only the explicit `vector:true` route is a named decline.
    let dir = tempfile::tempdir().expect("tempdir");
    // Hermeticity: shadow any ambient user config so this workspace
    // resolves to no backend even when `~/.config` names one.
    std::fs::write(dir.path().join(".guidance-context.json"), "{}").expect("shadow config");
    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    let node =
        GuidanceNode::bound(db, Some(dir.path().to_path_buf()), "no-backend").expect("bound");
    assert!(!node.has_embedder(), "no backend configured");
    let _ = node.search("anything", 10).expect("fused degrades");
}

#[test]
fn adapter_hits_carry_provenance_and_positions() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join(".guidance-context.json"), "{}").expect("shadow config");
    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    seed_pair(&db, dir.path());
    let node = GuidanceNode::bound(db, Some(dir.path().to_path_buf()), "prov-node").expect("bound");

    let hits = node.search("parity_adapter_zebra", 10).expect("search");
    assert!(!hits.is_empty());
    for (position, hit) in hits.iter().enumerate() {
        assert_eq!(hit.rank, position + 1);
        assert_eq!(hit.provenance.node.0, "prov-node");
        assert_eq!(hit.provenance.source_path, hit.path);
        assert!(!hit.path.is_empty());
    }
}

#[tokio::test]
async fn server_plus_adapter_matches_direct_search() {
    use fluent_mcp::server::Server;
    use fluent_mcp::taxonomy::Scope;
    let dir = tempfile::tempdir().expect("tempdir");
    // Hermeticity: shadow any ambient user config (no backend, no network).
    std::fs::write(dir.path().join(".guidance-context.json"), "{}").expect("shadow config");
    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    seed_pair(&db, dir.path());
    let node = Arc::new(
        GuidanceNode::bound(db.clone(), Some(dir.path().to_path_buf()), "fed-node").expect("bound"),
    );
    let server = Server::new();
    GuidanceNode::register(server.registry(), node.clone()).expect("register");

    let query = "parity_adapter_zebra";
    let outcomes = server.search(query, &Scope::all()).await.expect("search");
    assert_eq!(outcomes.len(), 1);
    let direct: Vec<String> = node
        .search(query, 10)
        .expect("direct")
        .into_iter()
        .map(|hit| hit.id)
        .collect();
    let served: Vec<String> = outcomes[0].hits.iter().map(|hit| hit.id.clone()).collect();
    assert_eq!(served, direct, "Server path serves the adapter faithfully");
    assert!(!outcomes[0].abstained);

    let merged = server
        .search_merged(query, &Scope::all(), &NodeId::new("fed-node"), &[])
        .await
        .expect("merged");
    assert_eq!(merged.len(), served.len());
    assert!(merged.iter().all(|hit| hit.provenance.node.0 == "fed-node"));
}
