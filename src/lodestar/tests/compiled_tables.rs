//! Compiled-table persistence tests: content-keyed artifact
//! discipline (stable keys, round-trips, corrupt and wrong-key
//! reads refuse), canonical export/import identity, and
//! fresh-vs-warmed behavioral parity on the intent goldens.
//! Hermetic: tempdirs, no network, no model.

use super::compiled_tables::{content_key, load_tables, save_tables};

fn sample_tables() -> spacy_rs::tokenizer::CompiledTables {
    spacy_rs::tokenizer::CompiledTables {
        format_version: spacy_rs::tokenizer::COMPILED_TABLES_VERSION,
        rules: vec![spacy_rs::tokenizer::CompiledRule {
            key: "U.S.".to_string(),
            tokens: vec![spacy_rs::tokenizer::CompiledToken {
                orth: "U.S.".to_string(),
                norm: None,
            }],
            phrase: vec![1, 2, 3],
            in_matcher: true,
        }],
    }
}

#[test]
fn content_key_is_stable_hex() {
    let first = content_key();
    assert_eq!(first.len(), 64);
    assert_eq!(first, content_key());
    assert!(first.chars().all(|c| c.is_ascii_hexdigit()));
}

#[test]
fn save_load_round_trips() {
    let dir = tempfile::tempdir().expect("tempdir");
    save_tables(dir.path(), &sample_tables()).expect("save");
    let back = load_tables(dir.path()).expect("loads");
    assert_eq!(back, sample_tables());
}

#[test]
fn corrupt_bytes_read_as_none() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path()).expect("mkdirs");
    std::fs::write(
        dir.path().join(super::compiled_tables::TABLES_FILE),
        b"{\"magic\":",
    )
    .expect("write");
    assert!(load_tables(dir.path()).is_none());
}

#[test]
fn wrong_key_read_as_none() {
    let dir = tempfile::tempdir().expect("tempdir");
    save_tables(dir.path(), &sample_tables()).expect("save");
    let path = dir.path().join(super::compiled_tables::TABLES_FILE);
    let mut raw = std::fs::read_to_string(&path).expect("read");
    raw = raw.replacen(&content_key()[..16], "0000000000000000", 1);
    std::fs::write(&path, raw).expect("rewrite");
    assert!(load_tables(dir.path()).is_none());
}

#[test]
fn export_import_round_trips_canonical() {
    let fresh = spacy_rs::pipeline::NlpPipeline::en_default().expect("pipeline builds");
    let first = fresh.tokenizer().export_compiled().expect("exports");
    let bytes_first =
        serde_json::to_string(&first).expect("canonical bytes");
    let vocab = std::sync::Arc::new(spacy_rs::vocab::Vocab::new(
        spacy_rs::lang::en::lexicon_config(),
    ));
    let rebuilt = spacy_rs::tokenizer::Tokenizer::import_compiled(
        &vocab,
        &spacy_rs::lang::en::tokenizer_config(),
        &first,
    )
    .expect("imports");
    let doc_a = fresh
        .tokenizer()
        .tokenize("which functions call grant_token")
        .expect("tokenizes");
    let doc_b = rebuilt
        .tokenize("which functions call grant_token")
        .expect("tokenizes");
    let words = |doc: &spacy_rs::doc::Doc| {
        (0..doc.len())
            .map(|i| doc.token(i).lemma)
            .collect::<Vec<_>>()
    };
    assert_eq!(words(&doc_a), words(&doc_b));
    let second = rebuilt.export_compiled().expect("re-exports");
    assert_eq!(
        bytes_first,
        serde_json::to_string(&second).expect("canonical bytes"),
        "canonical form is stable across the round trip"
    );
}

#[test]
fn warmed_pipeline_matches_fresh_on_goldens_and_controls() {
    let fresh = spacy_rs::pipeline::NlpPipeline::en_default().expect("fresh builds");
    let snapshot = fresh.tokenizer().export_compiled().expect("exports");
    let dir = tempfile::tempdir().expect("tempdir");
    super::compiled_tables::save_tables(dir.path(), &snapshot).expect("save");
    let back = super::compiled_tables::load_tables(dir.path()).expect("loads");
    let warmed = spacy_rs::pipeline::NlpPipeline::en_default_with_tables(&back)
        .expect("warmed builds");
    let queries = [
        "who calls bump",
        "where is alpha defined",
        "how does sync decide",
        "what calls load",
        "asdf qwerty",
        "alpha",
        "",
    ];
    for query in queries {
        let fresh_verdict = super::intent::classify_with(&fresh, query);
        let warmed_verdict = super::intent::classify_with(&warmed, query);
        assert_eq!(
            (fresh_verdict.intent, fresh_verdict.target),
            (warmed_verdict.intent, warmed_verdict.target),
            "warmed agrees with fresh on {query:?}"
        );
    }
}
