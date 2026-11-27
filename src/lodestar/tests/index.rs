//! Fragment-index tests: FTS5 recall contract (AND-first, OR
//! fallback, symbol weighting, deterministic order), rebuild identity,
//! purge, concurrent opens, dump envelope, and filter pushdown.
//! Hermetic: tempdirs, no network, no model.

use super::index::{build_index, dump_jsonl, open_readonly, search, SearchFilter};
use super::perf::gen_corpus;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn fixture(root: &Path) {
    std::fs::write(root.join("a.rs"), "fn alpha() -> u64 {\n    1\n}\n").expect("write");
    std::fs::write(root.join("b.rs"), "fn beta() -> u64 {\n    alpha()\n}\n").expect("write");
    std::fs::write(root.join("c.py"), "def gamma():\n    return 1\n").expect("write");
}

fn tables_for(root: &Path, rels: &[&str]) -> Vec<(String, super::extract::FileSymbols)> {
    let plugins = super::extract::plugins();
    rels.iter()
        .map(|rel| {
            let text = std::fs::read_to_string(root.join(rel)).expect("read");
            let table = super::extract::extract_file(&plugins, rel, &text)
                .expect("extract")
                .expect("claimed");
            ((*rel).to_string(), table)
        })
        .collect()
}

fn build(root: &Path, db: &Path, rels: &[&str], deletes: &[String]) {
    let upserts = tables_for(root, rels);
    build_index(db, root, &upserts, deletes).expect("build");
}

#[test]
fn search_finds_symbols_by_name() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let db = dir.path().join("index.db");
    build(dir.path(), &db, &["a.rs", "b.rs", "c.py"], &[]);
    let conn = open_readonly(&db).expect("open");
    let hits = search(&conn, "gamma", 10, &SearchFilter::all()).expect("search");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path, "c.py");
    assert_eq!(hits[0].name, "gamma");
}

#[test]
fn symbol_name_outranks_body_mention() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let db = dir.path().join("index.db");
    build(dir.path(), &db, &["a.rs", "b.rs", "c.py"], &[]);
    let conn = open_readonly(&db).expect("open");
    let hits = search(&conn, "alpha", 10, &SearchFilter::all()).expect("search");
    assert!(hits.len() >= 2, "definition plus caller mention");
    assert_eq!(hits[0].path, "a.rs", "name match outranks body mention");
    assert_eq!(hits[0].name, "alpha");
}

#[test]
fn and_first_then_or_fallback_with_empty_on_unindexable() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let db = dir.path().join("index.db");
    build(dir.path(), &db, &["a.rs", "b.rs", "c.py"], &[]);
    let conn = open_readonly(&db).expect("open");
    let precise = search(&conn, "alpha beta", 10, &SearchFilter::all()).expect("search");
    assert_eq!(precise[0].name, "beta", "AND-first wins when it hits");
    let fallback = search(&conn, "alpha gamma", 10, &SearchFilter::all()).expect("search");
    assert!(
        !fallback.is_empty(),
        "OR fallback recalls when AND is empty"
    );
    assert!(fallback.iter().any(|hit| hit.name == "alpha"));
    assert!(fallback.iter().any(|hit| hit.name == "gamma"));
    let empty = search(&conn, "!!!", 10, &SearchFilter::all()).expect("search");
    assert!(empty.is_empty(), "unindexable never match-all");
}

#[test]
fn scores_descend_and_stay_positive() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let db = dir.path().join("index.db");
    build(dir.path(), &db, &["a.rs", "b.rs", "c.py"], &[]);
    let conn = open_readonly(&db).expect("open");
    let hits = search(&conn, "alpha", 10, &SearchFilter::all()).expect("search");
    assert!(hits.iter().all(|hit| hit.score > 0.0));
    let mut ordered = true;
    for pair in hits.windows(2) {
        if pair[0].score < pair[1].score {
            ordered = false;
        }
    }
    assert!(ordered, "rank order must not rise");
}

#[test]
fn rebuild_is_byte_identical() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let first = dir.path().join("first.db");
    let second = dir.path().join("second.db");
    build(dir.path(), &first, &["a.rs", "b.rs", "c.py"], &[]);
    build(dir.path(), &second, &["a.rs", "b.rs", "c.py"], &[]);
    let queries = ["alpha", "beta", "gamma", "alpha beta", "u64"];
    for query in queries {
        let left = search(
            &open_readonly(&first).expect("open"),
            query,
            10,
            &SearchFilter::all(),
        )
        .expect("search");
        let right = search(
            &open_readonly(&second).expect("open"),
            query,
            10,
            &SearchFilter::all(),
        )
        .expect("search");
        let key =
            |hit: &super::index::IndexHit| format!("{}|{}|{:.6}", hit.path, hit.name, hit.score);
        assert_eq!(
            left.iter().map(key).collect::<Vec<_>>(),
            right.iter().map(key).collect::<Vec<_>>(),
            "query {query} must recall identically"
        );
    }
    let mut first_dump = Vec::new();
    dump_jsonl(&open_readonly(&first).expect("open"), &mut first_dump).expect("dump");
    let mut second_dump = Vec::new();
    dump_jsonl(&open_readonly(&second).expect("open"), &mut second_dump).expect("dump");
    assert_eq!(first_dump, second_dump);
}

#[test]
fn purge_removes_deleted_files_from_fts_and_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let db = dir.path().join("index.db");
    build(dir.path(), &db, &["a.rs", "b.rs", "c.py"], &[]);
    std::fs::remove_file(dir.path().join("b.rs")).expect("delete");
    build(dir.path(), &db, &["a.rs", "c.py"], &["b.rs".to_string()]);
    let conn = open_readonly(&db).expect("open");
    let hits = search(&conn, "beta", 10, &SearchFilter::all()).expect("search");
    assert!(hits.is_empty(), "purged file leaves no rows");
    let kept = search(&conn, "alpha", 10, &SearchFilter::all()).expect("search");
    assert!(kept.iter().any(|hit| hit.path == "a.rs"));
}

#[test]
fn filter_pushdown_restricts_to_listed_paths() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let db = dir.path().join("index.db");
    build(dir.path(), &db, &["a.rs", "b.rs", "c.py"], &[]);
    let conn = open_readonly(&db).expect("open");
    let filter = SearchFilter {
        paths: Some(vec!["b.rs".to_string()]),
    };
    let hits = search(&conn, "alpha", 10, &filter).expect("search");
    assert!(hits.iter().all(|hit| hit.path == "b.rs"));
    let none = SearchFilter {
        paths: Some(Vec::new()),
    };
    assert!(search(&conn, "alpha", 10, &none)
        .expect("search")
        .is_empty());
}

#[test]
fn dump_envelope_framing_counts_rows() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let db = dir.path().join("index.db");
    build(dir.path(), &db, &["a.rs", "b.rs", "c.py"], &[]);
    let conn = open_readonly(&db).expect("open");
    let mut out = Vec::new();
    let rows = dump_jsonl(&conn, &mut out).expect("dump");
    let lines: Vec<&str> = std::str::from_utf8(&out).expect("utf8").lines().collect();
    assert!(lines.len() >= 2);
    let begin: serde_json::Value = serde_json::from_str(lines[0]).expect("json");
    assert_eq!(begin["event"], "begin");
    let summary: serde_json::Value = serde_json::from_str(lines[lines.len() - 1]).expect("json");
    assert_eq!(summary["event"], "summary");
    assert_eq!(summary["rows"], rows);
    assert_eq!(lines.len() - 2, rows as usize);
    for line in &lines[1..lines.len() - 1] {
        let row: serde_json::Value = serde_json::from_str(line).expect("json");
        assert_eq!(row["event"], "result");
        assert!(row["row"].get("path").is_some());
        assert!(row["row"].get("name").is_some());
    }
}

#[test]
fn concurrent_opens_and_searches_hold() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let db = dir.path().join("index.db");
    build(dir.path(), &db, &["a.rs", "b.rs", "c.py"], &[]);
    let mut handles = Vec::new();
    for _ in 0..8 {
        let db = db.clone();
        handles.push(std::thread::spawn(move || {
            let conn = open_readonly(&db).expect("open");
            for _ in 0..25 {
                let hits = search(&conn, "alpha", 10, &SearchFilter::all()).expect("search");
                assert!(!hits.is_empty());
            }
        }));
    }
    for handle in handles {
        handle.join().expect("thread");
    }
}

#[test]
fn bulk_corpus_indexes_and_recalls_deterministically() {
    let dir = tempfile::tempdir().expect("tempdir");
    gen_corpus(dir.path(), 20_261_126, 650).expect("gen");
    let mut rels: Vec<String> = Vec::new();
    let mut dirs = vec![dir.path().to_path_buf()];
    while let Some(current) = dirs.pop() {
        for entry in std::fs::read_dir(&current).expect("read") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                rels.push(
                    path.strip_prefix(dir.path())
                        .expect("prefix")
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
    }
    rels.sort_unstable();
    let rel_refs: Vec<&str> = rels.iter().map(String::as_str).collect();
    let first = dir.path().join("first.db");
    let second = dir.path().join("second.db");
    build(dir.path(), &first, &rel_refs, &[]);
    build(dir.path(), &second, &rel_refs, &[]);
    let mut dumps = BTreeMap::new();
    for (name, db) in [("first", first), ("second", second)] {
        let conn = open_readonly(&PathBuf::from(&db)).expect("open");
        let mut out = Vec::new();
        dump_jsonl(&conn, &mut out).expect("dump");
        dumps.insert(name, out);
    }
    assert_eq!(dumps["first"], dumps["second"]);
}

fn fragment_texts(conn: &rusqlite::Connection) -> Vec<(String, String, String)> {
    let mut statement = conn
        .prepare("SELECT id, content_text, doc FROM fragments ORDER BY id")
        .expect("prepare");
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("query")
        .map(|row| row.expect("row"))
        .collect()
}

#[test]
fn doc_column_carries_extracted_prose() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("a.rs"),
        "/// Loads the thing.\nfn alpha() -> u64 {\n    1\n}\nfn bare() -> u64 {\n    2\n}\n",
    )
    .expect("write");
    let db = dir.path().join("index.db");
    build(dir.path(), &db, &["a.rs"], &[]);
    let conn = open_readonly(&db).expect("open");
    let rows = fragment_texts(&conn);
    let documented: Vec<&(String, String, String)> = rows
        .iter()
        .filter(|(id, _, _)| id.contains("alpha"))
        .collect();
    assert_eq!(documented.len(), 1);
    assert!(
        documented[0].2.contains("Loads the thing"),
        "documented symbol carries its prose, got: {}",
        documented[0].2
    );
    let plain: Vec<&(String, String, String)> = rows
        .iter()
        .filter(|(id, _, _)| id.contains("bare"))
        .collect();
    assert_eq!(plain.len(), 1);
    assert!(
        plain[0].2.is_empty(),
        "undocumented symbols keep the column empty"
    );
}

#[test]
fn caller_names_are_reachable_from_callee_fragments() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), "fn alpha() -> u64 {\n    1\n}\n").expect("write");
    std::fs::write(
        dir.path().join("b.rs"),
        "fn beta() -> u64 {\n    alpha()\n}\n",
    )
    .expect("write");
    let db = dir.path().join("index.db");
    build(dir.path(), &db, &["a.rs", "b.rs"], &[]);
    let conn = open_readonly(&db).expect("open");
    // Cross-file caller name lands on the callee fragment: the raw
    // source never mentions "beta", so only denormalization can.
    let rows = fragment_texts(&conn);
    let alpha: Vec<&(String, String, String)> = rows
        .iter()
        .filter(|(id, _, _)| id.contains("alpha"))
        .collect();
    assert_eq!(alpha.len(), 1);
    assert!(
        alpha[0].1.split_whitespace().any(|token| token == "beta"),
        "callee fragment names its cross-file caller: {}",
        alpha[0].1
    );
    // FTS reachability, both directions: the tokenizer splits
    // call-site punctuation, so assertions run at the match layer.
    let mut b_stmt = conn
        .prepare(
            "SELECT f.id FROM fragments f JOIN fragments_fts AS ft ON f.rowid = ft.rowid WHERE fragments_fts MATCH 'beta'",
        )
        .expect("prepare");
    let beta_hits: Vec<String> = b_stmt
        .query_map([], |row| row.get(0))
        .expect("query")
        .map(|row| row.expect("row"))
        .collect();
    assert!(
        beta_hits.iter().any(|id| id.contains("a.rs")),
        "caller name resolves to the callee file: {beta_hits:?}"
    );
    let mut a_stmt = conn
        .prepare(
            "SELECT f.id FROM fragments f JOIN fragments_fts AS ft ON f.rowid = ft.rowid WHERE fragments_fts MATCH 'alpha'",
        )
        .expect("prepare");
    let alpha_hits: Vec<String> = a_stmt
        .query_map([], |row| row.get(0))
        .expect("query")
        .map(|row| row.expect("row"))
        .collect();
    assert!(
        alpha_hits.iter().any(|id| id.contains("b.rs")),
        "callee name resolves to the caller file: {alpha_hits:?}"
    );
}

#[test]
fn edge_change_names_its_defining_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), "fn alpha() -> u64 {\n    1\n}\n").expect("write");
    std::fs::write(
        dir.path().join("b.rs"),
        "fn beta() -> u64 {\n    alpha()\n}\n",
    )
    .expect("write");
    let db = dir.path().join("index.db");
    // Only the callee is indexed: the caller's edge is new, so the
    // callee's defining file is affected although never stale.
    build(dir.path(), &db, &["a.rs"], &[]);
    let conn = open_readonly(&db).expect("open");
    let batch = tables_for(dir.path(), &["b.rs"]);
    let new_calls = super::index::normalized_calls(&batch);
    let stale: std::collections::BTreeSet<String> =
        ["b.rs".to_string()].into_iter().collect();
    let affected = super::index::edge_affected_files(
        &conn,
        &new_calls,
        &stale,
        &std::collections::BTreeSet::new(),
    )
    .expect("affected");
    assert_eq!(affected, vec!["a.rs".to_string()]);
}

#[test]
fn match_and_keeps_all_or_drops_filler() {
    // Flood control budgets the OR fallback, never the precision
    // arm: AND-served queries replay byte-identically, and only
    // the fallback swaps filler breadth for content words. The
    // reverse (budgeting AND) starved prose goldens whose rank
    // legitimately grounds question phrasing.
    let groups = vec![
        vec!["where".to_string()],
        vec!["is".to_string()],
        vec!["cascade".to_string()],
        vec!["defined".to_string()],
    ];
    let (and_expr, or_expr) =
        super::index::build_fts_match_groups(&groups, &[]).expect("match");
    for filler in ["\"where\"", "\"is\"", "\"defined\""] {
        assert!(
            and_expr.contains(filler),
            "precision arm keeps {filler}: {and_expr}"
        );
        assert!(
            !or_expr.contains(filler),
            "fallback drops {filler}: {or_expr}"
        );
    }
    assert!(and_expr.contains("\"cascade\"") && or_expr.contains("\"cascade\""));
}

#[test]
fn match_filter_never_silences() {
    let groups = vec![vec!["where".to_string()], vec!["is".to_string()]];
    let (and_expr, or_expr) =
        super::index::build_fts_match_groups(&groups, &[]).expect("match");
    assert!(and_expr.contains("\"where\"") && or_expr.contains("\"is\""));
}

fn dump_fragments(db: &Path) -> Vec<(String, String, String, String)> {
    let conn = open_readonly(db).expect("open");
    let mut statement = conn
        .prepare(
            "SELECT id, symbol_name, content_text, doc FROM fragments ORDER BY id",
        )
        .expect("prepare");
    statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .expect("query")
        .map(|row| row.expect("row"))
        .collect()
}

#[test]
fn fragment_skips_leave_untouched_rows_byte_identical() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let db = dir.path().join("index.db");
    build(dir.path(), &db, &["a.rs", "b.rs", "c.py"], &[]);
    std::fs::write(dir.path().join("b.rs"), "fn beta() -> u64 {\n    alpha()\n    2\n}\n")
        .expect("edit");
    let before = dump_fragments(&db);
    let upserts = tables_for(dir.path(), &["b.rs"]);
    let mut skip = std::collections::BTreeSet::new();
    skip.insert(("a.rs".to_string(), "alpha".to_string()));
    let report =
        super::index::build_index_with(&db, dir.path(), &upserts, &[], &skip).expect("rebuild");
    assert_eq!(report.fragments_deleted, 1, "only beta's row drops");
    assert_eq!(report.fragments_inserted, 1, "only beta's row lands");
    let after = dump_fragments(&db);
    for row in &before {
        if row.1 == "alpha" {
            assert!(after.contains(row), "untouched row survives verbatim");
        }
    }
}

#[test]
fn skipped_names_still_insert_when_missing() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let db = dir.path().join("index.db");
    build(dir.path(), &db, &["a.rs"], &[]);
    let upserts = tables_for(dir.path(), &["b.rs"]);
    let mut skip = std::collections::BTreeSet::new();
    skip.insert(("b.rs".to_string(), "beta".to_string()));
    let report =
        super::index::build_index_with(&db, dir.path(), &upserts, &[], &skip).expect("build");
    assert_eq!(report.fragments_inserted, 1, "missing rows always land");
    let names: Vec<String> = dump_fragments(&db)
        .into_iter()
        .map(|row| row.1)
        .collect();
    assert!(names.contains(&"beta".to_string()));
}

#[test]
fn preload_parity_holds_with_skip_set() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let db_a = dir.path().join("a.db");
    let db_b = dir.path().join("b.db");
    build(dir.path(), &db_a, &["a.rs", "b.rs", "c.py"], &[]);
    build(dir.path(), &db_b, &["a.rs", "b.rs", "c.py"], &[]);
    std::fs::write(dir.path().join("b.rs"), "fn beta2() -> u64 {\n    9\n}\n").expect("edit");
    let upserts = tables_for(dir.path(), &["b.rs"]);
    let empty = std::collections::BTreeSet::new();
    super::index::build_index_with(&db_a, dir.path(), &upserts, &[], &empty).expect("no-skip");
    let mut skip = std::collections::BTreeSet::new();
    skip.insert(("b.rs".to_string(), "beta".to_string()));
    skip.insert(("b.rs".to_string(), "beta2".to_string()));
    super::index::build_index_with(&db_b, dir.path(), &upserts, &[], &skip).expect("skip");
    let dump = |db: &std::path::Path| {
        let conn = open_readonly(db).expect("open");
        let mut out = Vec::new();
        dump_jsonl(&conn, &mut out).expect("dump");
        out
    };
    assert_eq!(dump(&db_a), dump(&db_b), "preload path lands identical rows");
}
