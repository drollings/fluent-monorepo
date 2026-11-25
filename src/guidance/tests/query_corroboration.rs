//! Corroboration contract: lemma keys confirm precise hits, never
//! discover. Included via `#[path]` forwarder in
//! `query/corroboration.rs`, per repo convention.

use super::{corroborate, CORROBORATION_FLOOR, CORROBORATION_WINDOW};

fn terms(words: &[&str]) -> Vec<String> {
    words.iter().map(ToString::to_string).collect()
}

#[test]
fn shared_key_corroborates_across_spellings() {
    // Serving and core vocabularies canonicalize the same way, so a
    // renamed symbol corroborates through its concept key.
    let hit = corroborate(
        &["tally items".to_string(), "totals two numbers".to_string()],
        &terms(&["tallyItems"]),
        CORROBORATION_FLOOR,
        CORROBORATION_WINDOW,
    );
    assert!(hit.corroborated(CORROBORATION_FLOOR), "shared concept key confirms: {hit:?}");
}

#[test]
fn unrelated_query_shares_nothing() {
    let hit = corroborate(
        &["tally items".to_string()],
        &terms(&["zebra", "qqq"]),
        CORROBORATION_FLOOR,
        CORROBORATION_WINDOW,
    );
    assert!(!hit.corroborated(CORROBORATION_FLOOR), "no shared key, no corroboration: {hit:?}");
}

#[test]
fn proximity_requires_windowed_cooccurrence() {
    // Two query terms in one phrase within the window corroborate
    // with proximity; the same terms scattered across phrases do
    // not — proximity is co-occurrence, not co-presence.
    let near = corroborate(
        &["alpha helper".to_string()],
        &terms(&["alpha", "helper"]),
        CORROBORATION_FLOOR,
        1,
    );
    assert!(near.proximate, "adjacent terms are proximal: {near:?}");
    let far = corroborate(
        &["alpha blah blah blah helper".to_string()],
        &terms(&["alpha", "helper"]),
        CORROBORATION_FLOOR,
        1,
    );
    assert!(
        !far.proximate,
        "window 1 excludes a distance-4 pair: {far:?}"
    );
    let wide = corroborate(
        &["alpha blah blah blah helper".to_string()],
        &terms(&["alpha", "helper"]),
        CORROBORATION_FLOOR,
        4,
    );
    assert!(wide.proximate, "window 4 admits it: {wide:?}");
    // A single query term can corroborate by key but never by
    // proximity — proximity needs a pair to be near.
    let single = corroborate(&["alpha helper".to_string()], &terms(&["alpha"]), 1, 1);
    assert!(!single.proximate, "one term is never proximal: {single:?}");
}

#[test]
fn empty_sides_never_corroborate() {
    assert!(
        !corroborate(&[], &terms(&["alpha"]), CORROBORATION_FLOOR, CORROBORATION_WINDOW)
            .corroborated(CORROBORATION_FLOOR)
    );
    assert!(
        !corroborate(&["alpha helper".to_string()], &[], CORROBORATION_FLOOR, CORROBORATION_WINDOW)
            .corroborated(CORROBORATION_FLOOR)
    );
}

/// Lemma-only matches never enter the set: a fragment reachable
/// *only* through the lemma table is dropped by construction, while
/// the storage primitive itself still finds it (the test would pass
/// on the old route and fail by design on the new one — so a green
/// run proves the route is gone, not the test is vacuous).
#[test]
fn lemma_only_matches_are_dropped_never_served() {
    use crate::query::db_storage::GuidanceDbStorage;
    use crate::query::recall::{RecallPolicy, RecallStorage};
    use crate::query::search_db::GuidanceSearchDb;
    use crate::search_types::FileInfo;
    use std::sync::Arc;

    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    let file = FileInfo {
        id: "f".to_string(),
        absolute_path: "/repo/a.rs".to_string(),
        relative_path: "a.rs".to_string(),
        root_path: String::new(),
        size_bytes: 64,
        last_modified_time: 100,
        content_hash: None,
        kind: Some(crate::search_types::FileKind::Code),
        format: "rust".to_string(),
        index_status: None,
    };
    let fragment = |id: &str, text: &str, name: Option<&str>| {
        crate::search_types::EntityFragment {
            id: id.to_string(),
            group: None,
            file_id: "f".to_string(),
            range: crate::search_types::FragmentSpan::File,
            content: crate::search_types::FragmentContent::Text {
                text: text.to_string(),
            },
            metadata: name.map(|name| {
                crate::search_types::EntityMetadata::Code {
                    symbol_type: crate::search_types::CodeSymbolType::Function,
                    symbol_name: Some(name.to_string()),
                    scope: None,
                    node_type: None,
                    signature: None,
                    doc: None,
                    modifiers: vec![],
                }
            }),
        }
    };
    // A recalls through FTS ("alpha"); B matches nothing lexically.
    db.upsert_fragments(
        &crate::query::db_storage::file_record(&file),
        &[
            crate::query::db_storage::fragment_record(&fragment("a", "alpha", Some("alpha"))),
            crate::query::db_storage::fragment_record(&fragment("b", "zzz qq", None)),
        ],
        &[],
    )
    .expect("upsert");
    // ...but B carries the lemma the query normalizes to.
    db.insert_fragment_lemmas(&[
        crate::query::search_db::FragmentLemma {
            fragment_id: "b".to_string(),
            lemma: "alpha".to_string(),
            confidence: 1.0,
        },
        crate::query::search_db::FragmentLemma {
            fragment_id: "b".to_string(),
            lemma: "beta".to_string(),
            confidence: 1.0,
        },
    ])
    .expect("lemmas");
    // The primitive still resolves the lemma (the route is gone, not
    // the table): without this the test below would be vacuous.
    let storage = GuidanceDbStorage::new(&db);
    assert!(
        !storage
            .search_lemmas(
                &["alpha".to_string()],
                10,
                &Default::default()
            )
            .expect("lemma primitive works")
            .is_empty(),
        "lemma table must contain the trap or the test proves nothing"
    );

    let plan = crate::query::hybrid::plan_from_query(
        "alpha",
        &crate::query::planner::QueryPlanner::plan("alpha", false),
        10,
    );
    // Keep-all policy isolates the route: no gate masks a lemma
    // discovery, so a green run proves the route is gone.
    let policy = RecallPolicy::default();
    let output =
        crate::query::recall::run_recall_with_policy(&plan, &storage, None, None, policy)
            .expect("recall");
    let ids: Vec<&str> = output
        .hits
        .iter()
        .map(|hit| hit.entity.id.as_str())
        .collect();
    assert!(ids.contains(&"a"), "precise hit serves: {ids:?}");
    assert!(
        !ids.iter().any(|id| id.contains('b')),
        "lemma-only fragment dropped: {ids:?}"
    );
}
