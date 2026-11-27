//! Second-node federation: a C++ workspace beside the Rust one,
//! both registered, neither leaking into the other. Isolation first:
//! same-shape DBs, own files, own roots — then recall per node.
//!
//! Included via `#[path]` forwarder in `adapter.rs`.

use super::*;
use fluent_mcp::server::Server;
use fluent_mcp::taxonomy::Scope;
use guidance_core::query::ingest::ingest_text_file;
use guidance_core::query::search_db::GuidanceSearchDb;
use guidance_core::search_types::FileInfo;
use std::sync::Arc;

fn file_info(id: &str, absolute: &std::path::Path, relative: &str, format: &str) -> FileInfo {
    FileInfo {
        id: id.to_string(),
        absolute_path: absolute.to_string_lossy().into_owned(),
        relative_path: relative.to_string(),
        root_path: String::new(),
        size_bytes: 128,
        last_modified_time: 100,
        content_hash: None,
        kind: Some(guidance_core::search_types::FileKind::Code),
        format: format.to_string(),
        index_status: None,
    }
}

const RUST_LIB: &str = r#"/// Adds two numbers.
pub fn parity_add(a: i32, b: i32) -> i32 {
    a + b
}
"#;

const CPP_LIB: &str = r#"/// Adds two numbers.
int parity_add(int a, int b) {
    return a + b;
}
"#;

/// Two workspaces, two DBs, two nodes, one server: the M9 isolation
/// rig. Same shape, own files, own roots.
fn two_node_rig() -> (
    tempfile::TempDir,
    Server,
    Arc<GuidanceNode>,
    Arc<GuidanceNode>,
) {
    let dir = tempfile::tempdir().expect("tempdir");
    let rust_root = dir.path().join("rust-ws");
    let cpp_root = dir.path().join("cpp-ws");
    std::fs::create_dir_all(&rust_root).expect("mkdir rust");
    std::fs::create_dir_all(&cpp_root).expect("mkdir cpp");
    std::fs::write(rust_root.join(".guidance-context.json"), "{}").expect("shadow rust");
    std::fs::write(cpp_root.join(".guidance-context.json"), "{}").expect("shadow cpp");

    let rust_file = rust_root.join("parity.rs");
    std::fs::write(&rust_file, RUST_LIB).expect("write rust");
    let rust_db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    ingest_text_file(
        rust_db.as_ref(),
        &file_info("rs1", &rust_file, "parity.rs", "rust"),
        RUST_LIB,
        None,
        None,
    )
    .expect("ingest rust");

    let cpp_file = cpp_root.join("parity.cpp");
    std::fs::write(&cpp_file, CPP_LIB).expect("write cpp");
    let cpp_db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    ingest_text_file(
        cpp_db.as_ref(),
        &file_info("cpp1", &cpp_file, "parity.cpp", "cpp"),
        CPP_LIB,
        None,
        None,
    )
    .expect("ingest cpp");

    let rust_node =
        Arc::new(GuidanceNode::bound(rust_db, Some(rust_root), "rust-node").expect("bound rust"));
    let cpp_node = Arc::new(
        GuidanceNode::bound(cpp_db, Some(cpp_root), "cpp-node")
            .expect("bound cpp")
            .with_languages(vec!["cpp".to_string()]),
    );
    let server = Server::new();
    GuidanceNode::register(server.registry(), rust_node.clone()).expect("register rust");
    GuidanceNode::register(server.registry(), cpp_node.clone()).expect("register cpp");
    (dir, server, rust_node, cpp_node)
}

#[test]
fn second_node_registers_beside_the_first() {
    let (_dir, server, rust_node, cpp_node) = two_node_rig();
    let listed = server.describe();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].node.0, "cpp-node");
    assert_eq!(listed[1].node.0, "rust-node");
    assert_eq!(rust_node.describe().languages, vec!["rust".to_string()]);
    assert_eq!(cpp_node.describe().languages, vec!["cpp".to_string()]);
    // Distinct roots, distinct kinds: agents tell sources apart.
    assert_ne!(listed[0].root, listed[1].root);
}

#[tokio::test]
async fn node_scope_serves_only_that_node() {
    let (_dir, server, _, _) = two_node_rig();
    let rust_only = server
        .search("parity_add", &Scope::node(NodeId::new("rust-node")))
        .await
        .expect("search rust");
    assert_eq!(rust_only.len(), 1);
    assert_eq!(rust_only[0].node.0, "rust-node");
    assert!(
        rust_only[0]
            .hits
            .iter()
            .all(|hit| hit.provenance.node.0 == "rust-node")
    );

    let cpp_only = server
        .search("parity_add", &Scope::node(NodeId::new("cpp-node")))
        .await
        .expect("search cpp");
    assert_eq!(cpp_only.len(), 1);
    assert_eq!(cpp_only[0].node.0, "cpp-node");
    assert!(
        cpp_only[0]
            .hits
            .iter()
            .all(|hit| hit.provenance.node.0 == "cpp-node")
    );
}

#[tokio::test]
async fn shared_symbol_resolves_in_both_nodes_with_provenance() {
    // `parity_add` exists in both workspaces: both answer, each hit
    // tagged — a merged blur would be unusable for porting.
    let (_dir, server, _, _) = two_node_rig();
    let outcomes = server
        .search("parity_add", &Scope::all())
        .await
        .expect("fan-out");
    assert_eq!(outcomes.len(), 2);
    for outcome in &outcomes {
        assert!(!outcome.hits.is_empty(), "{} abstained", outcome.node.0);
        assert!(
            outcome
                .hits
                .iter()
                .all(|hit| hit.provenance.node == outcome.node)
        );
    }
    let nodes: Vec<&str> = outcomes.iter().map(|o| o.node.0.as_str()).collect();
    assert_eq!(nodes, vec!["cpp-node", "rust-node"]);
}

#[tokio::test]
async fn merged_cross_node_hits_keep_provenance_end_to_end() {
    let (_dir, server, _, _) = two_node_rig();
    let merged = server
        .search_merged("parity_add", &Scope::all(), &NodeId::new("rust-node"), &[])
        .await
        .expect("merged");
    assert!(!merged.is_empty());
    assert!(merged.iter().all(|hit| !hit.provenance.node.0.is_empty()));
    assert!(merged.iter().any(|hit| hit.path == "parity.rs"));
    assert!(merged.iter().any(|hit| hit.path == "parity.cpp"));
}

#[test]
fn cross_node_duplicate_roots_stay_refused() {
    // M7 confinement re-run with two live nodes: a third node
    // claiming the C++ root fails closed, however well-formed.
    let (dir, server, _, _) = two_node_rig();
    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    let squatter = Arc::new(
        GuidanceNode::bound(db, Some(dir.path().join("cpp-ws")), "squatter").expect("bound"),
    );
    let err = GuidanceNode::register(server.registry(), squatter).expect_err("must refuse");
    assert!(matches!(err, AdapterError::DuplicateRoot(_)), "{err:?}");
}

#[test]
fn each_node_confines_to_its_own_root() {
    // A stale row from the other workspace in one node's DB is
    // dropped by that node's filter — isolation holds row by row,
    // not just registry by registry.
    let dir = tempfile::tempdir().expect("tempdir");
    let rust_root = dir.path().join("rust-ws");
    std::fs::create_dir_all(&rust_root).expect("mkdir");
    std::fs::write(rust_root.join(".guidance-context.json"), "{}").expect("shadow config");
    let foreign = dir.path().join("cpp-ws").join("parity.cpp");
    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    ingest_text_file(
        db.as_ref(),
        &file_info("stale", &foreign, "parity.cpp", "cpp"),
        CPP_LIB,
        None,
        None,
    )
    .expect("ingest foreign row");
    let node = GuidanceNode::bound(db, Some(rust_root), "rust-stale").expect("bound");
    let hits = node.search("parity_add", 10).expect("search");
    assert!(
        hits.iter().all(|hit| hit.path != "parity.cpp"),
        "foreign row filtered: {:?}",
        hits.iter().map(|hit| &hit.id).collect::<Vec<_>>()
    );
}
