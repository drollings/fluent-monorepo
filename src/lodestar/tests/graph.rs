//! Module-discovery and call-web goldens over the synced index:
//! sorted nodes/edges, dangling imports kept visible, collisions
//! listed, unknown focus empty, depth capped, rebuilds identical.
//! Hermetic: tempdirs, no model.

use super::graph::{call_web, module_graph, CALL_WEB_SCHEMA, MODULE_GRAPH_SCHEMA};

fn fixture(root: &std::path::Path) {
    std::fs::write(
        root.join("app.rs"),
        "use store::Item;\nfn run() {\n    boot();\n    Item::load();\n    helper();\n}\n",
    )
    .expect("write");
    std::fs::write(
        root.join("store.rs"),
        "pub struct Item;\nimpl Item {\n    fn load(&self) {}\n}\nfn helper() {}\n",
    )
    .expect("write");
    std::fs::write(root.join("other.rs"), "fn helper() {}\nfn lone() {}\n").expect("write");
    std::fs::write(
        root.join("dangle.rs"),
        "use nowhere::Thing;\nfn stray() {}\n",
    )
    .expect("write");
}

fn index_db(dir: &std::path::Path) -> rusqlite::Connection {
    let plugins = super::extract::plugins();
    let mut rels = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(current) = dirs.pop() {
        for entry in std::fs::read_dir(&current).expect("read") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                rels.push(
                    path.strip_prefix(dir)
                        .expect("prefix")
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
    }
    rels.sort_unstable();
    let upserts: Vec<(String, super::extract::FileSymbols)> = rels
        .into_iter()
        .filter_map(|rel| {
            let text = std::fs::read_to_string(dir.join(&rel)).expect("read");
            super::extract::extract_file(&plugins, &rel, &text)
                .expect("extract")
                .map(|table| (rel, table))
        })
        .collect();
    let db = dir.join("index.db");
    super::index::build_index(&db, dir, &upserts, &[]).expect("build");
    super::index::open_readonly(&db).expect("open")
}

#[test]
fn module_graph_lists_files_with_resolved_and_dangling_edges() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let conn = index_db(dir.path());
    let graph = module_graph(&conn).expect("graph");
    let paths: Vec<&str> = graph.nodes.iter().map(|node| node.path.as_str()).collect();
    assert_eq!(paths, vec!["app.rs", "dangle.rs", "other.rs", "store.rs"]);
    let app = graph
        .nodes
        .iter()
        .find(|node| node.path == "app.rs")
        .expect("app node");
    assert_eq!(app.symbols, 1);
    assert!(!app.hash.is_empty(), "nodes carry content hashes");
    let edge = graph
        .edges
        .iter()
        .find(|edge| edge.from == "app.rs")
        .expect("app edge");
    assert_eq!(edge.to.as_deref(), Some("store.rs"));
    assert_eq!(edge.specifier, "store::Item");
    let dangling = graph
        .edges
        .iter()
        .find(|edge| edge.from == "dangle.rs")
        .expect("dangling edge kept");
    assert_eq!(dangling.to, None, "unresolved imports stay visible");
    assert_eq!(dangling.specifier, "nowhere::Thing");
    let value = serde_json::to_value(&graph).expect("json");
    assert_eq!(value["schema"], MODULE_GRAPH_SCHEMA);
}

#[test]
fn call_web_centers_on_focus_with_verified_edges() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let conn = index_db(dir.path());
    let web = call_web(&conn, "helper", 1).expect("web");
    assert_eq!(web.focus, "helper");
    assert_eq!(web.depth, 1);
    let names: Vec<(&str, &str)> = web
        .nodes
        .iter()
        .map(|node| (node.path.as_str(), node.name.as_str()))
        .collect();
    assert!(
        names.contains(&("other.rs", "helper")) && names.contains(&("store.rs", "helper")),
        "collisions all listed, never top-1: {names:?}"
    );
    assert!(
        names.contains(&("app.rs", "run")),
        "the verified caller joins at depth 1: {names:?}"
    );
    let incoming = web
        .edges
        .iter()
        .find(|edge| edge.callee == "helper" && edge.caller_file == "app.rs")
        .expect("caller edge");
    assert_eq!(incoming.line, 5);
    assert!(
        incoming.caller_id.is_some(),
        "unambiguous caller resolves to its id"
    );
    let value = serde_json::to_value(&web).expect("json");
    assert_eq!(value["schema"], CALL_WEB_SCHEMA);
}

#[test]
fn call_web_leaves_ambiguous_callees_unresolved() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let conn = index_db(dir.path());
    let web = call_web(&conn, "run", 1).expect("web");
    let helper_edge = web
        .edges
        .iter()
        .find(|edge| edge.callee == "helper")
        .expect("helper edge");
    assert_eq!(
        helper_edge.callee_id, None,
        "two helper defs means no guess"
    );
}

#[test]
fn call_web_unknown_focus_is_empty_not_an_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let conn = index_db(dir.path());
    let web = call_web(&conn, "missing_symbol", 2).expect("web");
    assert!(web.nodes.is_empty());
    assert!(web.edges.is_empty());
}

#[test]
fn call_web_refuses_depth_beyond_the_cap() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let conn = index_db(dir.path());
    let error = call_web(&conn, "run", 9).expect_err("depth must refuse");
    assert!(
        error.to_string().contains("9"),
        "refusal names the depth: {error}"
    );
}

#[test]
fn graphs_rebuild_byte_identical() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let conn = index_db(dir.path());
    let first = serde_json::to_string(&module_graph(&conn).expect("graph")).expect("json");
    let second = serde_json::to_string(&module_graph(&conn).expect("graph")).expect("json");
    assert_eq!(first, second);
    let first = serde_json::to_string(&call_web(&conn, "helper", 2).expect("web")).expect("json");
    let second = serde_json::to_string(&call_web(&conn, "helper", 2).expect("web")).expect("json");
    assert_eq!(first, second);
}
