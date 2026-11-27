//! Exact-verb goldens: symbol/callers/calls/implementations over the
//! index, with disambiguation ids, caller-verified lines, wrapper-only
//! callers, and empty-on-unknown. Hermetic: tempdirs, no model.

use super::verbs::{callers, calls, implementations, symbol};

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
        root.join("traits.rs"),
        "trait Store {\n    fn load(&self);\n}\nstruct Disk;\nimpl Store for Disk {\n    fn load(&self) {}\n}\n",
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
fn symbol_returns_every_collision_with_stable_ids() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let conn = index_db(dir.path());
    let hits = symbol(&conn, "helper").expect("search");
    assert_eq!(hits.len(), 2, "both definitions, never top-1 guess");
    assert_ne!(hits[0].id, hits[1].id);
    assert!(hits.iter().any(|hit| hit.path == "store.rs"));
    assert!(hits.iter().any(|hit| hit.path == "other.rs"));
}

#[test]
fn symbol_is_empty_on_unknown_names() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let conn = index_db(dir.path());
    assert!(symbol(&conn, "missing").expect("search").is_empty());
    assert!(callers(&conn, "missing").expect("search").is_empty());
    assert!(calls(&conn, "missing").expect("search").is_empty());
    assert!(
        implementations(&conn, "missing")
            .expect("search")
            .is_empty()
    );
}

#[test]
fn callers_carry_verified_lines_and_find_wrapper_only_callers() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let conn = index_db(dir.path());
    let hits = callers(&conn, "load").expect("search");
    assert_eq!(hits.len(), 1, "only the wrapper names it");
    assert_eq!(hits[0].caller_file, "app.rs");
    assert_eq!(hits[0].caller.as_deref(), Some("run"));
    assert_eq!(hits[0].line, 4);
    assert_eq!(hits[0].callee, "load");
}

#[test]
fn calls_lists_outgoing_callees_with_lines() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let conn = index_db(dir.path());
    let hits = calls(&conn, "run").expect("search");
    let callees: Vec<&str> = hits.iter().map(|hit| hit.callee.as_str()).collect();
    assert!(callees.contains(&"boot"));
    assert!(callees.contains(&"load"));
    assert!(callees.contains(&"helper"));
    let load = hits.iter().find(|hit| hit.callee == "load").expect("load");
    assert_eq!(load.line, 4);
    assert_eq!(load.caller_file, "app.rs");
}

#[test]
fn implementations_collect_same_named_methods() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let conn = index_db(dir.path());
    let hits = implementations(&conn, "load").expect("search");
    let paths: Vec<&str> = hits.iter().map(|hit| hit.path.as_str()).collect();
    assert!(paths.contains(&"store.rs"), "impl method");
    assert!(paths.contains(&"traits.rs"), "trait impl method");
    assert!(hits.iter().all(|hit| hit.kind == "method"));
}

#[test]
fn higher_order_passing_invents_no_edges() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("ho.rs"),
        "fn target() {}\nfn apply(f: fn()) {\n    f();\n}\nfn main() {\n    apply(target);\n}\n",
    )
    .expect("write");
    let conn = index_db(dir.path());
    let hits = callers(&conn, "target").expect("search");
    assert!(
        hits.is_empty(),
        "argument passing is not resolution evidence"
    );
}
