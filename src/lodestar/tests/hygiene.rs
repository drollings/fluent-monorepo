//! Golden-text leak lint tests: a planted multi-word query
//! fires; single tokens, literal-class queries, self-quotes, test
//! regions, tests/bench/doc dirs, and golden files never do.
//! Included via `#[path]` forwarder, per repo convention.
//! Hermetic: temp fixture trees only.

use super::hygiene::*;
use std::fs;

fn fixture(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    for (rel, body) in files {
        let path = dir.path().join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("mkdirs");
        }
        fs::write(&path, body).expect("write");
    }
    dir
}

fn query(id: &str, text: &str, relevant: &[&str], class: &str) -> GoldenQuery {
    GoldenQuery {
        id: id.to_string(),
        text: text.to_string(),
        relevant: relevant.iter().map(ToString::to_string).collect(),
        class: class.to_string(),
    }
}

fn prose(id: &str, text: &str) -> GoldenQuery {
    query(id, text, &["elsewhere.rs"], "concept")
}

#[test]
fn clean_tree_reports_no_leaks() {
    let dir = fixture(&[("src/lib.rs", "pub fn clean() {}\n")]);
    let queries = vec![prose("q1", "where is the thing defined")];
    assert!(find_leaks(&queries, dir.path()).is_empty());
}

#[test]
fn planted_multi_word_query_fires() {
    let dir = fixture(&[(
        "src/lib.rs",
        "// where is the thing defined\npub fn x() {}\n",
    )]);
    let queries = vec![prose("q1", "where is the thing defined")];
    let hits = find_leaks(&queries, dir.path());
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].query_id, "q1");
    assert!(hits[0].file.ends_with("src/lib.rs"));
}

#[test]
fn literal_class_queries_never_fire() {
    let dir = fixture(&[("src/lib.rs", "invalid JSON: {e}\n")]);
    let queries = vec![query("q1", "invalid JSON: {e}", &[], "literal")];
    assert!(find_leaks(&queries, dir.path()).is_empty());
}

#[test]
fn self_quote_in_own_answer_is_not_a_leak() {
    let dir = fixture(&[("src/lib.rs", "// where is the thing defined\n")]);
    let queries = vec![query(
        "q1",
        "where is the thing defined",
        &["src/lib.rs"],
        "concept",
    )];
    assert!(find_leaks(&queries, dir.path()).is_empty());
}

#[test]
fn inline_cfg_test_regions_are_out_of_scope() {
    let dir = fixture(&[(
        "src/lib.rs",
        "#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {\n        assert!(true, \"where is the thing defined\");\n    }\n}\n",
    )]);
    let queries = vec![prose("q1", "where is the thing defined")];
    assert!(find_leaks(&queries, dir.path()).is_empty());
}

#[test]
fn cfg_test_use_item_does_not_swallow_later_modules() {
    let dir = fixture(&[(
        "src/lib.rs",
        "#[cfg(test)]\nuse super::*;\nmod product {\n    pub const NOTE: &str = \"where is the thing defined\";\n}\n",
    )]);
    let queries = vec![prose("q1", "where is the thing defined")];
    let hits = find_leaks(&queries, dir.path());
    assert_eq!(hits.len(), 1);
}

#[test]
fn single_token_queries_never_fire() {
    let dir = fixture(&[("src/lib.rs", "fn tallyItems() {}\n")]);
    let queries = vec![query("q1", "tallyItems", &[], "identifier")];
    assert!(find_leaks(&queries, dir.path()).is_empty());
}

#[test]
fn tests_bench_doc_and_golden_files_are_out_of_scope() {
    let dir = fixture(&[
        ("tests/fixture.rs", "where is the thing defined\n"),
        ("bench/notes.md", "where is the thing defined\n"),
        ("doc/guide.md", "where is the thing defined\n"),
        (
            "bench/goldens/q.jsonl",
            "{\"query\":\"where is the thing defined\"}\n",
        ),
    ]);
    let queries = vec![prose("q1", "where is the thing defined")];
    assert!(find_leaks(&queries, dir.path()).is_empty());
}
