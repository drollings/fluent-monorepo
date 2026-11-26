//! Lemma tests: shared-normalizer convergence, stem protection,
//! engine-boundary tripwire, differential parity with the engine,
//! and paraphrase sets moving together. Hermetic: stub-free rule
//! engine, tempdirs, no model, no network.

use super::lemma::{expanded_terms, lemma_groups, surface_groups};

#[test]
fn surface_forms_survive_expansion() {
    for term in ["keeper", "wicket", "alpha", "store", "terminal"] {
        assert!(
            expanded_terms(term).contains(&term.to_string()),
            "{term} must stay searchable"
        );
    }
}

#[test]
fn plurals_converge_both_directions() {
    let plural = expanded_terms("files");
    assert!(plural.contains(&"file".to_string()));
    assert!(plural.contains(&"files".to_string()));
    let singular = expanded_terms("file");
    assert!(singular.contains(&"file".to_string()));
}

#[test]
fn hyphen_bridge_compounds_both_directions() {
    let groups = lemma_groups("re-process");
    assert_eq!(groups.len(), 1, "one hyphenated chunk, one group");
    assert!(groups[0].contains(&"re".to_string()));
    assert!(groups[0].contains(&"process".to_string()));
    assert!(groups[0].contains(&"reprocess".to_string()));
    let plain = lemma_groups("reprocess files");
    assert_eq!(plain.len(), 2);
}

#[test]
fn stem_protection_holds_both_directions() {
    let terminal = expanded_terms("terminal");
    assert!(!terminal.iter().any(|term| term.contains('_')));
    assert!(!terminal.contains(&"terminal_failure".to_string()));
    let compound = expanded_terms("terminal_failure");
    assert!(!compound.contains(&"terminal".to_string()));
}

#[test]
fn engine_gap_reprocess_family_stays_split() {
    // Tripwire, not a promise: the rule engine maps reprocess and
    // reprocessing to disjoint forms in every context probed, so no
    // shared normalizer built on it can converge them. If this test
    // ever fails, the engine tables changed — celebrate, then
    // re-measure the recall goldens.
    let verb = expanded_terms("reprocess");
    let gerund = expanded_terms("reprocessing");
    assert!(verb.iter().all(|term| !gerund.contains(term)));
}

#[test]
fn differential_parity_with_engine_on_code_tokens() {
    use std::sync::Arc;
    let vocab = Arc::new(spacy_rs::vocab::Vocab::new(
        spacy_rs::lang::en::lexicon_config(),
    ));
    let tokenizer = spacy_rs::lang::en::tokenizer(vocab).expect("tokenizer");
    let rules = spacy_rs::pipeline::RuleAnnotator::en_default();
    for text in [
        "keeper wicket",
        "CloseWaker",
        "terminal_failure",
        "files",
        "u64",
        "loadStore",
        "alpha beta",
        "store",
    ] {
        let doc = tokenizer.tokenize(text).expect("tokenize");
        let set = rules.annotate(&doc);
        let mut engine = std::collections::BTreeSet::new();
        for record in set.records() {
            // Surface always (backward compat); lemmas pass the
            // keep filter — the normalizer's exact contract.
            engine.insert(record.text.to_lowercase());
            let lower = record.lemma.to_lowercase();
            if lower != record.text.to_lowercase() && super::lemma::keep_variant(&lower) {
                engine.insert(lower);
            }
        }
        let mine: std::collections::BTreeSet<String> = expanded_terms(text).into_iter().collect();
        assert_eq!(mine, engine, "parity on {text:?}");
    }
}

#[test]
fn paraphrase_sets_move_together() {
    let a: std::collections::BTreeSet<String> =
        expanded_terms("reprocessing files").into_iter().collect();
    let b: std::collections::BTreeSet<String> = expanded_terms("files").into_iter().collect();
    assert!(a.is_superset(&b), "rewordings keep the shared terms");
    assert_eq!(expanded_terms("keeper"), expanded_terms("keeper"));
}

#[test]
fn inflection_recalls_across_forms() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), "fn files() {}\nfn file() {}\n").expect("write");
    std::fs::write(dir.path().join("b.rs"), "fn keeper() {}\n").expect("write");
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
    let staged = super::vectors::Memtable::default();
    for query in ["files file", "file files"] {
        let out = super::recall::recall(&conn, &staged, query, None, 10).expect("recall");
        assert_eq!(out.rung, Some(super::recall::Rung::Phrase));
        let names: Vec<&str> = out
            .hits
            .iter()
            .map(|hit| hit.id.split('\0').nth(1).unwrap_or_default())
            .collect();
        assert!(names.contains(&"files"), "{query} recalls files");
        assert!(names.contains(&"file"), "{query} recalls file");
        assert!(
            !names.contains(&"keeper"),
            "{query} keeps the unrelated out"
        );
    }
    let out = super::recall::recall(&conn, &staged, "keeper", None, 10).expect("recall");
    assert_eq!(out.rung, Some(super::recall::Rung::Precise));
    assert_eq!(out.hits.len(), 1);
}

#[test]
fn surface_groups_cover_exactly_the_surface_forms() {
    let groups = surface_groups("keeper files");
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0], vec!["keeper".to_string()]);
    assert_eq!(groups[1], vec!["files".to_string()]);
}

#[test]
fn surface_groups_bridge_hyphens_like_lemma_groups() {
    let groups = surface_groups("re-process");
    assert_eq!(groups.len(), 1);
    for part in ["re", "process", "reprocess"] {
        assert!(groups[0].contains(&part.to_string()), "missing {part}");
    }
}

#[test]
fn lemma_expansion_adds_variants_past_surface() {
    let surface: std::collections::BTreeSet<String> =
        surface_groups("files").into_iter().flatten().collect();
    let expanded: std::collections::BTreeSet<String> =
        expanded_terms("files").into_iter().collect();
    assert!(surface.is_subset(&expanded));
    assert!(expanded.len() > surface.len(), "expansion must add forms");
    assert!(expanded.contains("file"));
}
