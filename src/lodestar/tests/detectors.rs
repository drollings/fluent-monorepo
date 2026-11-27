//! Detector goldens + must-never-fire controls: doc extraction
//! for both languages, dead references with lemma-aware matching,
//! signature drift over recorded hashes, TODO aging, simhash
//! duplication, and template placeholders. Corpus cases carry the
//! stale/ok/verbose labels the later calibration reuses.

use super::detectors::{
    CorpusLabel, dead_refs, doc_hash, extract_doc_comments, near_duplicates, signature_drifted,
    simhash64, stale_todos, template_markers, todo_age_days, todo_markers,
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
    assert!(near_duplicates(&docs, 16).is_empty());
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
                // No todo_markers assertion here: extraction is not a
                // verdict, and aging needs file-age context this
                // text-only test cannot provide. Verdict-level
                // silence for marker-bearing ok docs lives in the
                // calibration report, with explicit file ages.
            }
            CorpusLabel::Verbose => {
                verbose += 1;
            }
        }
    }
    assert!(stale >= 3 && ok >= 3 && verbose >= 2, "corpus too small");
}

/// Pre-registered aging bar: shared with the detectors module
/// (single home — the calibration report asserts against the
/// shipped value, never a copy).
use super::detectors::STALE_TODO_DAYS as CAL_STALE_DAYS;
/// Fixed epoch for aging math, never the wall clock (matches the
/// existing threshold-test precedent).
const CAL_TODAY: i64 = 20_000;
/// Pre-registered duplication bar: planted near-copies fall
/// inside, distinct docs and all controls fall outside. Measured
/// on short docs: punctuation/word variants land at 5-14,
/// distinct prose at 19+. The gap (14, 19) sets 16 with margin
/// on both sides; extension-length copies that land inside the
/// gap are out of scope (documented, human eyes).
const CAL_DUP_DISTANCE: u32 = 16;

struct Expectation {
    dead: bool,
    template: bool,
    stale_todo: bool,
    file_age_days: i64,
}

fn calibration_matrix() -> Vec<(&'static str, Expectation)> {
    let old = |dead, template, stale_todo| Expectation {
        dead,
        template,
        stale_todo,
        file_age_days: 400,
    };
    vec![
        ("stale-dead-ref", old(true, false, false)),
        ("stale-dead-call", old(true, false, false)),
        ("stale-dead-quoted", old(true, false, false)),
        ("stale-placeholder", old(false, true, true)),
        ("stale-template-xxx", old(false, true, true)),
        ("stale-template-tbd", old(false, true, true)),
        ("stale-todo", old(false, false, true)),
        ("stale-todo-undated", old(false, false, true)),
        ("stale-dead-missing-mod", old(true, false, false)),
        ("stale-dead-verb", old(true, false, false)),
        ("stale-lorem", old(false, true, false)),
        (
            "stale-todo-old-file",
            Expectation {
                dead: false,
                template: false,
                stale_todo: true,
                file_age_days: 800,
            },
        ),
        ("stale-todo-explicit-2", old(false, false, true)),
        ("ok-plain", old(false, false, false)),
        ("ok-grounded", old(false, false, false)),
        ("ok-prose", old(false, false, false)),
        ("ok-grounded-multi", old(false, false, false)),
        (
            "ok-todo-fresh",
            Expectation {
                dead: false,
                template: false,
                stale_todo: false,
                file_age_days: 10,
            },
        ),
        ("ok-todo-future", old(false, false, false)),
        ("ok-parens", old(false, false, false)),
        ("ok-quoted-covered", old(false, false, false)),
        ("verbose-config", old(false, false, false)),
        ("verbose-loader", old(false, false, false)),
        ("verbose-parser", old(false, false, false)),
    ]
}

#[test]
fn calibration_report_per_detector() {
    let corpus = super::detectors::comment_corpus();
    let matrix = calibration_matrix();
    assert_eq!(
        corpus.len(),
        matrix.len(),
        "matrix covers every corpus case"
    );
    // Truth, predicted, correct per detector for the report.
    let mut dead = (0usize, 0usize, 0usize);
    let mut template = (0usize, 0usize, 0usize);
    let mut todo = (0usize, 0usize, 0usize);
    let mut misses = Vec::new();
    for (case, (id, expect)) in corpus.iter().zip(matrix.iter()) {
        assert_eq!(case.id, *id, "matrix follows corpus order");
        let dead_fired = !super::detectors::dead_refs(case.doc, &case.known).is_empty();
        let template_fired = !super::detectors::template_markers(case.doc).is_empty();
        let markers = super::detectors::todo_markers(case.doc);
        let todo_fired = !super::detectors::stale_todos(
            &markers,
            expect.file_age_days,
            CAL_TODAY,
            CAL_STALE_DAYS,
        )
        .is_empty();
        for (name, counts, expected, fired) in [
            ("dead_refs", &mut dead, expect.dead, dead_fired),
            ("template", &mut template, expect.template, template_fired),
            ("stale_todo", &mut todo, expect.stale_todo, todo_fired),
        ] {
            if expected {
                counts.0 += 1;
            }
            if fired {
                counts.1 += 1;
            }
            if expected && fired {
                counts.2 += 1;
            }
            if expected != fired {
                misses.push((case.id, name, expected, fired));
            }
        }
    }
    for (name, (truth, predicted, correct)) in [
        ("dead_refs", dead),
        ("template", template),
        ("stale_todo", todo),
    ] {
        let precision = correct as f64 / predicted.max(1) as f64;
        let recall = correct as f64 / truth.max(1) as f64;
        eprintln!(
            "calibration {name}: truth={truth} predicted={predicted} correct={correct} precision={precision:.3} recall={recall:.3}"
        );
        assert!(
            (precision - 1.0).abs() < f64::EPSILON,
            "{name} fired where it must stay silent: {misses:?}"
        );
        assert!(
            (recall - 1.0).abs() < f64::EPSILON,
            "{name} missed its stale cases: {misses:?}"
        );
    }
    assert!(misses.is_empty(), "calibration misses: {misses:?}");
    // Duplication sets: three near-copies of one comment plus
    // two distinct docs. The bar is the separation itself:
    // every planted pair falls inside, every distinct pair
    // falls outside — the test fails loudly if the data ever
    // stops supporting the threshold.
    let dup_planted = [
        "Loads the file from disk.",
        "Loads the file from disk!",
        "Loads the file from conduit.",
        "Parses the header row.",
        "Returns the row count.",
    ];
    let dup_found = super::detectors::near_duplicates(&dup_planted, CAL_DUP_DISTANCE);
    eprintln!("calibration duplication: planted pairs found: {dup_found:?}");
    assert_eq!(dup_found, vec![(0, 1), (0, 2), (1, 2)]);
    let dup_clean = [
        "Loads the file from disk.",
        "Parses the header row.",
        "Returns the row count.",
    ];
    assert!(
        super::detectors::near_duplicates(&dup_clean, CAL_DUP_DISTANCE).is_empty(),
        "distinct docs never pair"
    );
    // Drift pairs: moved interface with the same doc fires;
    // updated docs, identical rows, and missing hashes stay silent.
    let drift_cases = [
        (
            "drift-moved",
            "fn a(x: u64)",
            "fn a(x: u64, y: u64)",
            Some("h1"),
            Some("h1"),
            true,
        ),
        (
            "drift-doc-updated",
            "fn a(x: u64)",
            "fn a(x: u64, y: u64)",
            Some("h1"),
            Some("h2"),
            false,
        ),
        (
            "drift-same",
            "fn a(x: u64)",
            "fn a(x: u64)",
            Some("h1"),
            Some("h1"),
            false,
        ),
        (
            "drift-no-doc",
            "fn a(x: u64)",
            "fn a(x: u64, y: u64)",
            None,
            None,
            false,
        ),
    ];
    for (id, before, after, doc_before, doc_after, expected) in drift_cases {
        let fired = super::detectors::signature_drifted(before, after, doc_before, doc_after);
        eprintln!("calibration drift {id}: fired={fired} expected={expected}");
        assert_eq!(fired, expected, "drift verdict wrong: {id}");
    }
}
