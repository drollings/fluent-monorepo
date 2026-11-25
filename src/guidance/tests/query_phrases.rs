//! Phrase-posting round trip (included via `#[path]` forwarder in
//! `query/search_db/phrases.rs`, per repo convention).

use super::*;
use crate::query::search_db::GuidanceSearchDb;
use std::sync::Arc;

fn phrase(file: &str, fragment: &str, text: &str, kind: &str) -> PhraseRecord {
    PhraseRecord {
        file_id: file.to_string(),
        fragment_id: fragment.to_string(),
        phrase: text.to_string(),
        kind: kind.to_string(),
    }
}

fn seed_file(db: &GuidanceSearchDb, file: &str, absolute: &str) {
    use crate::query::search_db::FileRecord;
    db.upsert_fragments(
        &FileRecord {
            id: file.to_string(),
            absolute_path: absolute.to_string(),
            relative_path: file.to_string(),
            root_path: String::new(),
            size_bytes: 64,
            last_modified_time: 100,
            kind: Some("code".to_string()),
            format: "rust".to_string(),
            content_hash: None,
            index_status: Some("indexed".to_string()),
            fail_count: 0,
            last_error: None,
        },
        &[crate::query::search_db::FragmentRecord {
            id: format!("{file}#frag"),
            group: None,
            file_id: file.to_string(),
            range_json: "{\"kind\":\"file\"}".to_string(),
            content_kind: "code".to_string(),
            content_text: Some("pub fn probe() {}".to_string()),
            cjk_text: String::new(),
            symbol_type: Some("function".to_string()),
            symbol_name: Some("probe".to_string()),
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
    .expect("upsert file");
}

#[test]
fn phrase_postings_round_trip_per_file() {
    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    seed_file(&db, "a", "/repo/a.rs");
    seed_file(&db, "b", "/repo/b.rs");
    let wrote = db
        .replace_phrases(&[
            phrase("a", "a#frag", "does alpha", "doc"),
            phrase("a", "a#frag", "alpha", "name"),
            phrase("b", "b#frag", "does beta", "doc"),
        ])
        .expect("replace");
    assert_eq!(wrote, 3);
    let back = db.phrases_for_file("a").expect("read back");
    assert_eq!(
        back.iter()
            .map(|row| (row.phrase.as_str(), row.kind.as_str()))
            .collect::<Vec<_>>(),
        vec![("alpha", "name"), ("does alpha", "doc")]
    );
    // Per-file replace scope: touching A leaves B alone.
    db.replace_phrases(&[phrase("a", "a#frag", "alpha", "name")])
        .expect("replace a");
    assert_eq!(db.phrases_for_file("a").expect("read a").len(), 1);
    assert_eq!(db.phrases_for_file("b").expect("read b").len(), 1);
}

#[test]
fn phrase_postings_skip_unknown_fragments_without_failing() {
    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    seed_file(&db, "a", "/repo/a.rs");
    // The fragment was never committed: dropped, never an error —
    // phrases ride the fragment commit, they never gate it.
    let wrote = db
        .replace_phrases(&[phrase("a", "missing#frag", "does ghost", "doc")])
        .expect("replace tolerates");
    assert_eq!(wrote, 0);
    assert!(db.phrases_for_file("a").expect("read").is_empty());
}

#[test]
fn repeated_terms_intern_once() {
    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    seed_file(&db, "a", "/repo/a.rs");
    seed_file(&db, "b", "/repo/b.rs");
    db.replace_phrases(&[
        phrase("a", "a#frag", "shared claim", "doc"),
        phrase("b", "b#frag", "shared claim", "doc"),
    ])
    .expect("replace");
    assert_eq!(db.phrases_for_file("a").expect("read a").len(), 1);
    assert_eq!(db.phrases_for_file("b").expect("read b").len(), 1);
}

#[test]
fn duplicate_fragment_phrase_collapses_to_one_posting() {
    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    seed_file(&db, "a", "/repo/a.rs");
    // Name and signature heads often normalize identically: one
    // posting survives, the commit never fails on the key.
    let wrote = db
        .replace_phrases(&[
            phrase("a", "a#frag", "alpha", "name"),
            phrase("a", "a#frag", "alpha", "signature"),
        ])
        .expect("replace tolerates duplicates");
    assert_eq!(wrote, 1);
    assert_eq!(db.phrases_for_file("a").expect("read").len(), 1);
}
