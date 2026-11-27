//! Composer goldens: every claimed edge renders its line number,
//! missing evidence renders as gaps never dropped, stale bytes label
//! loudly, collisions ride along as alternatives. Hermetic: tempdirs,
//! no model.

use super::composer::{ComposerInput, Freshness, compose, verify_file};
use super::intent::Intent;
use std::collections::{BTreeSet, HashMap};

fn fixture(root: &std::path::Path) {
    std::fs::write(
        root.join("app.rs"),
        "use store::Item;\nfn run() {\n    Item::load();\n    helper();\n}\n",
    )
    .expect("write");
    std::fs::write(
        root.join("store.rs"),
        "pub struct Item;\nimpl Item {\n    fn load(&self) {}\n}\nfn helper() {}\n",
    )
    .expect("write");
}

fn files_of(dir: &std::path::Path) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(current) = dirs.pop() {
        for entry in std::fs::read_dir(&current).expect("read") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                out.insert(
                    path.strip_prefix(dir)
                        .expect("prefix")
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
    }
    out
}

struct Harness {
    dir: tempfile::TempDir,
    conn: rusqlite::Connection,
    tables: Vec<super::extract::FileSymbols>,
}

fn harness() -> Harness {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let plugins = super::extract::plugins();
    let files = files_of(dir.path());
    let mut rels: Vec<String> = files.into_iter().collect();
    rels.sort_unstable();
    let mut upserts = Vec::new();
    for rel in &rels {
        let text = std::fs::read_to_string(dir.path().join(rel)).expect("read");
        let table = super::extract::extract_file(&plugins, rel, &text)
            .expect("extract")
            .expect("claimed");
        upserts.push((rel.clone(), table));
    }
    let db = dir.path().join("index.db");
    super::index::build_index(&db, dir.path(), &upserts, &[]).expect("build");
    let tables = upserts.into_iter().map(|(_, table)| table).collect();
    Harness {
        dir,
        conn: super::index::open_readonly(&db).expect("open"),
        tables,
    }
}

fn hashes(conn: &rusqlite::Connection) -> HashMap<String, String> {
    let mut statement = conn
        .prepare("SELECT path, hash FROM files")
        .expect("prepare");
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query")
        .map(|row| row.expect("row"))
        .collect()
}

fn input<'a>(
    harness: &'a Harness,
    hashes: &'a HashMap<String, String>,
    name: &'a str,
) -> ComposerInput<'a> {
    let symbols = super::verbs::symbol(&harness.conn, name).expect("symbol");
    let callers = super::verbs::callers(&harness.conn, name).expect("callers");
    let callees = super::verbs::calls(&harness.conn, name).expect("calls");
    let dependents = super::resolve::dependents_of(&harness.tables, "", None);
    ComposerInput {
        query: name,
        intent: Intent::Unknown,
        rung: None,
        attempted: vec![super::recall::Rung::Precise, super::recall::Rung::Phrase],
        symbols,
        callers,
        callees,
        dependents,
        file_hashes: hashes,
        root: harness.dir.path(),
        dropped_candidates: Vec::new(),
    }
}

#[test]
fn full_answer_correlates_everything_with_verified_lines() {
    let harness = harness();
    let file_hashes = hashes(&harness.conn);
    let tables = harness.tables.clone();
    let dependents = super::resolve::dependents_of(&tables, "store.rs", Some("load"));
    let symbols = super::verbs::symbol(&harness.conn, "load").expect("symbol");
    let callers = super::verbs::callers(&harness.conn, "load").expect("callers");
    let answer = compose(ComposerInput {
        query: "load",
        intent: Intent::DefinitionSeeking,
        rung: Some(super::recall::Rung::Precise),
        attempted: vec![super::recall::Rung::Precise],
        symbols,
        callers,
        callees: super::verbs::calls(&harness.conn, "run").expect("calls"),
        dependents,
        file_hashes: &file_hashes,
        root: harness.dir.path(),
        dropped_candidates: Vec::new(),
    });
    let symbol = answer.symbol.expect("primary symbol");
    assert_eq!(symbol.path, "store.rs");
    assert_eq!(symbol.name, "load");
    assert_eq!(symbol.start_line, 3);
    assert!(
        symbol
            .signature
            .as_deref()
            .is_some_and(|sig| sig.contains("fn load"))
    );
    assert!(symbol.doc.is_none(), "docstrings are comment-phase gaps");
    assert_eq!(answer.callers.len(), 1);
    assert_eq!(answer.callers[0].line, 3);
    assert_eq!(answer.callers[0].caller_file, "app.rs");
    assert!(answer.callees.iter().any(|hit| hit.callee == "load"));
    assert!(answer.impact.caller_files.contains(&"app.rs".to_string()));
    assert!(
        answer
            .citations
            .iter()
            .all(|cite| cite.freshness == Freshness::Fresh)
    );
    assert_eq!(answer.freshness, Freshness::Fresh);
    assert!(answer.gaps.iter().any(|gap| gap.contains("docstring")));
}

#[test]
fn unknown_symbol_answers_with_gaps_only() {
    let harness = harness();
    let file_hashes = hashes(&harness.conn);
    let answer = compose(input(&harness, &file_hashes, "missing"));
    assert!(answer.symbol.is_none());
    assert!(answer.citations.is_empty());
    assert!(!answer.gaps.is_empty(), "gaps never drop silently");
    assert!(answer.gaps.iter().any(|gap| gap.contains("missing")));
    assert_eq!(answer.freshness, Freshness::Unverified);
    assert_eq!(
        answer.confidence.axis,
        super::composer::ConfidenceAxis::ProducerOrderOnly
    );
}

#[test]
fn stale_bytes_label_never_silenced() {
    let harness = harness();
    std::fs::write(harness.dir.path().join("app.rs"), "fn run() {}\n").expect("rewrite");
    let file_hashes = hashes(&harness.conn);
    let answer = compose(input(&harness, &file_hashes, "load"));
    assert_eq!(answer.freshness, Freshness::Stale);
    assert!(
        answer
            .citations
            .iter()
            .any(|cite| cite.freshness == Freshness::Stale)
    );
    assert!(answer.gaps.iter().any(|gap| gap.contains("app.rs")));
}

#[test]
fn missing_callers_and_callees_render_as_gaps() {
    let harness = harness();
    let file_hashes = hashes(&harness.conn);
    let answer = compose(input(&harness, &file_hashes, "Item"));
    assert!(answer.symbol.is_some());
    assert!(answer.gaps.iter().any(|gap| gap.contains("caller")));
}

#[test]
fn collisions_ride_along_as_alternatives() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), "fn dup() {}\n").expect("write");
    std::fs::write(dir.path().join("b.rs"), "fn dup() {}\n").expect("write");
    let plugins = super::extract::plugins();
    let mut upserts = Vec::new();
    for rel in ["a.rs", "b.rs"] {
        let text = std::fs::read_to_string(dir.path().join(rel)).expect("read");
        let table = super::extract::extract_file(&plugins, rel, &text)
            .expect("extract")
            .expect("claimed");
        upserts.push((rel.to_string(), table));
    }
    let db = dir.path().join("index.db");
    super::index::build_index(&db, dir.path(), &upserts, &[]).expect("build");
    let conn = super::index::open_readonly(&db).expect("open");
    let mut file_hashes = HashMap::new();
    let mut statement = conn
        .prepare("SELECT path, hash FROM files")
        .expect("prepare");
    for row in statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query")
    {
        let (path, hash): (String, String) = row.expect("row");
        file_hashes.insert(path, hash);
    }
    let tables: Vec<super::extract::FileSymbols> =
        upserts.into_iter().map(|(_, table)| table).collect();
    let answer = compose(ComposerInput {
        query: "dup",
        intent: Intent::Unknown,
        rung: Some(super::recall::Rung::Precise),
        attempted: vec![super::recall::Rung::Precise],
        symbols: super::verbs::symbol(&conn, "dup").expect("symbol"),
        callers: Vec::new(),
        callees: Vec::new(),
        dependents: super::resolve::dependents_of(&tables, "a.rs", Some("dup")),
        file_hashes: &file_hashes,
        root: dir.path(),
        dropped_candidates: Vec::new(),
    });
    assert!(answer.symbol.is_some());
    assert_eq!(
        answer.alternatives.len(),
        1,
        "collisions never top-1 guessed"
    );
    assert_ne!(
        answer.symbol.as_ref().unwrap().id,
        answer.alternatives[0].id
    );
    assert!(
        answer.gaps.iter().any(|gap| gap.contains("ambiguous")),
        "collisions offer disambiguation, never silent top-1"
    );
}

#[test]
#[cfg_attr(not(unix), ignore)]
fn verify_file_refuses_escapes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outside = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("live.rs"), "fn live() {}\n").expect("write");
    std::fs::write(outside.path().join("secret.txt"), "classified\n").expect("write");
    std::os::unix::fs::symlink(
        outside.path().join("secret.txt"),
        dir.path().join("link.rs"),
    )
    .expect("link");
    let live_hash = common_core::hash::blake3_hex(
        std::fs::read(dir.path().join("live.rs"))
            .expect("read")
            .as_slice(),
    );
    // The indexed hash for the link matches the OUTSIDE target's
    // bytes: without containment, verification serves them as fresh.
    let secret_hash = common_core::hash::blake3_hex(
        std::fs::read(outside.path().join("secret.txt"))
            .expect("read")
            .as_slice(),
    );
    let indexed: HashMap<String, String> = HashMap::from([
        ("live.rs".to_string(), live_hash),
        ("link.rs".to_string(), secret_hash),
        ("../escape.rs".to_string(), "whatever".to_string()),
    ]);
    let (freshness, _) = verify_file(dir.path(), "live.rs", &indexed);
    assert_eq!(freshness, Freshness::Fresh);
    let (freshness, text) = verify_file(dir.path(), "link.rs", &indexed);
    assert_eq!(freshness, Freshness::Stale, "symlink escapes fail closed");
    assert!(text.is_none());
    let (freshness, text) = verify_file(dir.path(), "../escape.rs", &indexed);
    assert_eq!(freshness, Freshness::Stale, "dot-dot escapes fail closed");
    assert!(text.is_none());
}

#[test]
fn dropped_candidates_render_as_gaps_never_answers() {
    let harness = harness();
    let file_hashes = hashes(&harness.conn);
    let mut answered = input(&harness, &file_hashes, "missing");
    answered.dropped_candidates = vec!["store.rs:load (2 grounded atoms)".to_string()];
    let answer = compose(answered);
    assert!(answer.symbol.is_none());
    assert!(
        answer
            .gaps
            .iter()
            .any(|gap| gap.contains("dropped-never-served: store.rs:load")),
        "near-miss renders as a gap: {:?}",
        answer.gaps
    );
    let clean = input(&harness, &file_hashes, "missing");
    let clean_answer = compose(clean);
    assert!(
        clean_answer
            .gaps
            .iter()
            .all(|gap| !gap.contains("dropped-never-served")),
        "fail-open renders no dropped lines"
    );
}
