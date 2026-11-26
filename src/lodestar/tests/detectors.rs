//! Detector goldens + must-never-fire controls: doc extraction
//! for both languages, dead references with lemma-aware matching,
//! signature drift over recorded hashes, TODO aging, simhash
//! duplication, and template placeholders. Corpus cases carry the
//! stale/ok/verbose labels the later calibration reuses.

use super::detectors::{
    dead_refs, doc_hash, extract_doc_comments, near_duplicates, signature_drifted, simhash64,
    stale_todos, template_markers, todo_age_days, todo_markers, CorpusLabel,
};
use super::extract::CodeSymbol;
use std::collections::BTreeSet;

fn known(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(std::string::ToString::to_string).collect()
}

fn sym(name: &str, start: u32, end: u32) -> CodeSymbol {
    CodeSymbol {
        name: name.to_string(),
        kind: super::extract::SymbolKind::Function,
        start_line: start,
        end_line: end,
    }
}

#[test]
fn rust_doc_runs_attach_to_the_symbol_below() {
    let text = "/// Parses the header.\n/// Calls `parse_header`.\nfn run() {}\nfn bare() {}\n";
    let docs = extract_doc_comments("a.rs", text, &[sym("run", 3, 3), sym("bare", 4, 4)]);
    assert_eq!(docs.len(), 1);
    assert_eq!(docs[0].symbol, "run");
    assert!(docs[0].text.contains("Parses the header."));
    assert!(docs[0].text.contains("parse_header"));
}

#[test]
fn python_docstrings_and_comment_runs_attach() {
    let text = "# Loads the file.\n# Calls `loader`.\ndef load():\n    \"\"\"Loads the file.\"\"\"\n    pass\n";
    let docs = extract_doc_comments("b.py", text, &[sym("load", 3, 5)]);
    assert_eq!(docs.len(), 1);
    assert_eq!(docs[0].symbol, "load");
    assert!(docs[0].text.contains("Loads the file."));
}

#[test]
fn doc_hash_is_stable_hex_and_content_sensitive() {
    let first = doc_hash("Loads the file.");
    assert_eq!(first.len(), 64);
    assert_eq!(first, doc_hash("Loads the file."));
    assert_ne!(first, doc_hash("Loads the file!"));
}

#[test]
fn dead_refs_flags_only_missing_code_shapes() {
    let doc = "Calls `parse_header` then `emit_row`.";
    assert!(dead_refs(doc, &known(&["parse_header", "emit_row"])).is_empty());
    assert_eq!(
        dead_refs(doc, &known(&["parse_header"])),
        vec!["emit_row".to_string()]
    );
}

#[test]
fn dead_refs_matches_through_inflection() {
    let doc = "Rebuilds the `indexes` after parsing.";
    assert!(dead_refs(doc, &known(&["index"])).is_empty());
    assert_eq!(
        dead_refs(doc, &known(&["other"])),
        vec!["indexes".to_string()]
    );
}

#[test]
fn dead_refs_ignores_plain_prose_and_bare_words() {
    let doc = "Copyright 2026 Example Corp. MIT license. Processes rows quickly.";
    assert!(dead_refs(doc, &known(&[])).is_empty());
}

#[test]
fn drift_fires_only_when_the_signature_moved_alone() {
    assert!(signature_drifted("aa", "bb", Some("doc"), Some("doc")));
    assert!(!signature_drifted("aa", "aa", Some("doc"), Some("doc")));
    assert!(!signature_drifted("aa", "bb", Some("old"), Some("new")));
    assert!(!signature_drifted("aa", "bb", None, Some("doc")));
    assert!(!signature_drifted("aa", "bb", Some("doc"), None));
}

#[test]
fn todo_markers_carry_tags_lines_and_dates() {
    let text = "fn a() {}\n// TODO: fix the edge\n// FIXME(ann, 2020-01-01): stale note\n// XXX quick hack\n";
    let markers = todo_markers(text);
    assert_eq!(markers.len(), 3);
    assert_eq!(markers[0].tag, "TODO");
    assert_eq!(markers[0].line, 2);
    assert_eq!(markers[1].date.as_deref(), Some("2020-01-01"));
    assert_eq!(markers[2].tag, "XXX");
}

#[test]
fn todo_age_prefers_explicit_dates_over_file_age() {
    assert_eq!(
        todo_age_days(Some("2020-01-01"), 10, 20_000),
        20_000 - 18_262
    );
    assert_eq!(todo_age_days(None, 45, 20_000), 45);
}

#[test]
fn stale_todos_respects_the_threshold() {
    let text = "// TODO: old note\nfn a() {}\n";
    let markers = todo_markers(text);
    assert_eq!(stale_todos(&markers, 400, 20_000, 365).len(), 1);
    assert!(stale_todos(&markers, 10, 20_000, 365).is_empty());
}

#[test]
fn simhash_is_stable_and_hamming_counts_bits() {
    let tokens = ["loads", "the", "file"];
    assert_eq!(simhash64(&tokens), simhash64(&tokens));
    assert_eq!(super::detectors::hamming(0, 0), 0);
    assert_eq!(super::detectors::hamming(0b101, 0b110), 2);
}

#[test]
fn near_duplicates_finds_copies_not_prose() {
    let docs = [
        "Loads the file from disk.",
        "Loads the file from disk.",
        "Parses the header row quickly.",
    ];
    let pairs = near_duplicates(&docs, 12);
    assert_eq!(pairs, vec![(0, 1)]);
}

#[test]
fn template_placeholders_fire_but_headers_do_not() {
    assert!(template_markers("/// Loads the file.").is_empty());
    assert_eq!(
        template_markers("TODO: add documentation for this function"),
        vec!["TODO: add documentation".to_string()]
    );
    assert!(!template_markers("Lorem ipsum dolor sit amet").is_empty());
    for control in controls() {
        assert!(
            template_markers(control).is_empty(),
            "template fired on control: {control}"
        );
    }
}

fn controls() -> Vec<&'static str> {
    vec![
        "// Copyright 2026 Example Corp. MIT license.",
        "SAFETY: validates input lengths before use.",
        "Generated by build script. Do not edit.",
        "Confidential — internal use only.",
    ]
}

#[test]
fn controls_stay_silent_across_every_detector() {
    let docs: Vec<&str> = controls();
    for doc in &docs {
        assert!(dead_refs(doc, &known(&[])).is_empty(), "refs: {doc}");
        assert!(template_markers(doc).is_empty(), "template: {doc}");
        assert!(todo_markers(doc).is_empty(), "todo: {doc}");
    }
    assert!(near_duplicates(&docs, 12).is_empty());
    for doc in &docs {
        assert!(!signature_drifted("a", "a", Some(doc), Some(doc)));
    }
}

#[test]
fn corpus_labels_cover_stale_ok_and_verbose() {
    let corpus = super::detectors::comment_corpus();
    let mut stale = 0;
    let mut ok = 0;
    let mut verbose = 0;
    for case in &corpus {
        match case.label {
            CorpusLabel::Stale => {
                stale += 1;
                assert!(
                    !dead_refs(case.doc, &case.known).is_empty()
                        || !template_markers(case.doc).is_empty()
                        || !todo_markers(case.doc).is_empty(),
                    "stale case fires nothing: {}",
                    case.id
                );
            }
            CorpusLabel::Ok => {
                ok += 1;
                assert!(
                    dead_refs(case.doc, &case.known).is_empty(),
                    "ok refs: {}",
                    case.id
                );
                assert!(
                    template_markers(case.doc).is_empty(),
                    "ok template: {}",
                    case.id
                );
                assert!(todo_markers(case.doc).is_empty(), "ok todo: {}", case.id);
            }
            CorpusLabel::Verbose => {
                verbose += 1;
            }
        }
    }
    assert!(stale >= 3 && ok >= 3 && verbose >= 2, "corpus too small");
}
