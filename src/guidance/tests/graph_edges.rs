use super::*;

// Persisted dependency-graph inputs: `graph_edges` + `graph_symbols`
// round-trip through `replace_file_graph`, stale rows clear on rewrite,
// and `delete_file` / `drop_index` remove graph rows with the file.

fn graph_db() -> GuidanceSearchDb {
    GuidanceSearchDb::open_in_memory().expect("db")
}

#[test]
fn edge_and_symbol_rows_round_trip() {
    let db = graph_db();
    db.replace_file_graph(
        "/repo/src/a.ts",
        &["./b".to_string(), "pkg.sub".to_string()],
        &[("alpha".to_string(), vec!["beta".to_string()])],
    )
    .expect("write");

    let mut edges = db.graph_edge_rows().expect("read edges");
    edges.sort_by(|a, b| a.specifier.cmp(&b.specifier));
    assert_eq!(edges.len(), 2);
    assert_eq!(edges[0].importer, "/repo/src/a.ts");
    assert_eq!(edges[0].specifier, "./b");
    assert_eq!(edges[0].resolved, None);
    assert_eq!(edges[1].specifier, "pkg.sub");

    let symbols = db.graph_symbol_rows().expect("read symbols");
    assert_eq!(symbols.len(), 1);
    assert_eq!(symbols[0].name, "alpha");
    assert_eq!(symbols[0].file, "/repo/src/a.ts");
    assert_eq!(symbols[0].calls, vec!["beta".to_string()]);
}

#[test]
fn rewrite_clears_stale_graph_rows() {
    let db = graph_db();
    db.replace_file_graph(
        "/repo/src/a.ts",
        &["./b".to_string(), "./stale".to_string()],
        &[
            ("alpha".to_string(), vec!["beta".to_string()]),
            ("gone".to_string(), Vec::new()),
        ],
    )
    .expect("write");
    db.replace_file_graph("/repo/src/a.ts", &["./b".to_string()], &[])
        .expect("rewrite");

    let edges = db.graph_edge_rows().expect("read edges");
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].specifier, "./b");
    assert!(
        db.graph_symbol_rows().expect("read symbols").is_empty(),
        "expected empty"
    );
}

#[test]
fn duplicate_symbol_names_union_calls() {
    // Overloads share one (name, file) row; every def's calls survive.
    let db = graph_db();
    db.replace_file_graph(
        "/repo/src/a.rs",
        &[],
        &[
            ("run".to_string(), vec!["one".to_string()]),
            ("run".to_string(), vec!["two".to_string()]),
        ],
    )
    .expect("write");

    let symbols = db.graph_symbol_rows().expect("read symbols");
    assert_eq!(symbols.len(), 1);
    let mut calls = symbols[0].calls.clone();
    calls.sort();
    assert_eq!(calls, vec!["one".to_string(), "two".to_string()]);
}

#[test]
fn delete_file_removes_graph_rows() {
    let db = graph_db();
    let file = FileRecord {
        id: "file-a".to_string(),
        absolute_path: "/repo/src/a.ts".to_string(),
        relative_path: "src/a.ts".to_string(),
        root_path: "/repo".to_string(),
        size_bytes: 10,
        last_modified_time: 10,
        kind: Some("code".to_string()),
        format: "typescript".to_string(),
        content_hash: None,
        index_status: Some("indexed".to_string()),
        fail_count: 0,
        last_error: None,
    };
    db.replace_file(&file, &[], &[]).expect("fragments");
    db.replace_file_graph(
        "/repo/src/a.ts",
        &["./b".to_string()],
        &[("alpha".to_string(), Vec::new())],
    )
    .expect("graph");

    db.delete_file("file-a").expect("delete");
    assert!(
        db.graph_edge_rows().expect("edges").is_empty(),
        "expected empty"
    );
    assert!(
        db.graph_symbol_rows().expect("symbols").is_empty(),
        "expected empty"
    );
}

#[test]
fn drop_index_clears_graph_tables() {
    let db = graph_db();
    db.replace_file_graph(
        "/repo/src/a.ts",
        &["./b".to_string()],
        &[("alpha".to_string(), Vec::new())],
    )
    .expect("graph");

    db.drop_index().expect("drop");
    assert!(
        db.graph_edge_rows().expect("edges").is_empty(),
        "expected empty"
    );
    assert!(
        db.graph_symbol_rows().expect("symbols").is_empty(),
        "expected empty"
    );
}

#[test]
fn callers_lookup_resolves_calling_files() {
    // H-53: graph-anchored recall for Graph intent. Caller files
    // are those whose recorded calls name the target symbol.
    let db = graph_db();
    for (id, rel, text) in [
        (
            "caller",
            "src/caller.rs",
            "pub fn caller_fn() { target_sym() }\n",
        ),
        ("callee", "src/callee.rs", "pub fn target_sym() {}\n"),
    ] {
        db.upsert_fragments(
            &crate::query::search_db::FileRecord {
                id: id.to_string(),
                absolute_path: format!("/repo/{rel}"),
                relative_path: rel.to_string(),
                root_path: "/repo".to_string(),
                size_bytes: text.len() as u64,
                last_modified_time: 100,
                kind: Some("code".to_string()),
                format: "rust".to_string(),
                content_hash: None,
                index_status: Some("indexed".to_string()),
                fail_count: 0,
                last_error: None,
            },
            &[crate::query::search_db::FragmentRecord {
                id: format!("{id}-frag"),
                group: None,
                file_id: id.to_string(),
                range_json: "{\"kind\":\"file\"}".to_string(),
                content_kind: "text".to_string(),
                content_text: Some(text.to_string()),
                cjk_text: String::new(),
                symbol_type: Some("function".to_string()),
                symbol_name: Some(format!("{id}_fn")),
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
        .expect("upsert");
    }
    db.replace_file_graph(
        "/repo/src/caller.rs",
        &[],
        &[("caller_fn".to_string(), vec!["target_sym()".to_string()])],
    )
    .expect("caller graph");
    db.replace_file_graph(
        "/repo/src/callee.rs",
        &[],
        &[("target_sym".to_string(), vec![])],
    )
    .expect("callee graph");
    let callers = db.files_calling("target_sym").expect("lookup");
    assert_eq!(callers, vec!["caller".to_string()]);
    assert!(db.files_calling("missing_sym").expect("lookup").is_empty());
}

#[test]
fn callers_lookup_strips_dot_receivers() {
    // Calls record receivers (`lock.assert_owned()`): the lookup
    // must match the callee, never the receiver path.
    let db = graph_db();
    for (id, rel, text) in [
        (
            "caller",
            "src/caller.rs",
            "pub fn caller_fn() { lock.assert_owned() }\n",
        ),
        (
            "other",
            "src/other.rs",
            "pub fn other_fn() { self.terminal_failure() }\n",
        ),
    ] {
        db.upsert_fragments(
            &crate::query::search_db::FileRecord {
                id: id.to_string(),
                absolute_path: format!("/repo/{rel}"),
                relative_path: rel.to_string(),
                root_path: "/repo".to_string(),
                size_bytes: text.len() as u64,
                last_modified_time: 100,
                kind: Some("code".to_string()),
                format: "rust".to_string(),
                content_hash: None,
                index_status: Some("indexed".to_string()),
                fail_count: 0,
                last_error: None,
            },
            &[crate::query::search_db::FragmentRecord {
                id: format!("{id}-frag"),
                group: None,
                file_id: id.to_string(),
                range_json: "{\"kind\":\"file\"}".to_string(),
                content_kind: "text".to_string(),
                content_text: Some(text.to_string()),
                cjk_text: String::new(),
                symbol_type: Some("function".to_string()),
                symbol_name: Some(format!("{id}_fn")),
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
        .expect("upsert");
    }
    db.replace_file_graph(
        "/repo/src/caller.rs",
        &[],
        &[(
            "caller_fn".to_string(),
            vec![
                "lock.assert_owned()".to_string(),
                "adapter.import_specifiers".to_string(),
            ],
        )],
    )
    .expect("caller graph");
    db.replace_file_graph(
        "/repo/src/other.rs",
        &[],
        &[(
            "other_fn".to_string(),
            vec!["self.terminal_failure()".to_string()],
        )],
    )
    .expect("other graph");
    assert_eq!(
        db.files_calling("assert_owned").expect("lookup"),
        vec!["caller".to_string()]
    );
    assert_eq!(
        db.files_calling("import_specifiers").expect("lookup"),
        vec!["caller".to_string()]
    );
    assert!(db.files_calling("terminal").expect("lookup").is_empty());
}
