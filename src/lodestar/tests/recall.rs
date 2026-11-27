//! Recall-ladder tests: rung suppression by design, abstain
//! cascades, fusion arithmetic, deep-vector floors, and per-route
//! tripwires. Hermetic: tempdirs, stub vectors, no model.

use super::recall::{RRF_K, Route, RouteHits, fuse, recall};
use std::path::Path;

fn fixture(root: &Path) {
    std::fs::write(
        root.join("app.rs"),
        "fn uniquesym() {}\nfn keeper() {\n    wicket();\n}\nfn wicket() {}\n",
    )
    .expect("write");
}

fn build(root: &Path) -> (rusqlite::Connection, super::vectors::Memtable) {
    let plugins = super::extract::plugins();
    let text = std::fs::read_to_string(root.join("app.rs")).expect("read");
    let table = super::extract::extract_file(&plugins, "app.rs", &text)
        .expect("extract")
        .expect("claimed");
    let db = root.join("index.db");
    super::index::build_index(&db, root, &[("app.rs".to_string(), table)], &[]).expect("build");
    (
        super::index::open_readonly(&db).expect("open"),
        super::vectors::Memtable::default(),
    )
}

fn backfilled(root: &Path) -> (rusqlite::Connection, super::vectors::Memtable) {
    let (read, _) = build(root);
    let db = root.join("index.db");
    let write = rusqlite::Connection::open(&db).expect("open");
    super::vectors::backfill(&write, |text| {
        let digest = common_core::hash::blake3_hex(text.as_bytes());
        let mut dims = Vec::with_capacity(8);
        for chunk in 0..8 {
            let byte = u8::from_str_radix(&digest[2 * chunk..2 * chunk + 2], 16).expect("hex");
            dims.push(f32::from(byte) / 127.5 - 1.0);
        }
        let norm: f32 = dims.iter().map(|x| x * x).sum::<f32>().sqrt();
        dims.iter().map(|x| x / norm).collect()
    })
    .expect("backfill");
    (read, super::vectors::Memtable::default())
}

#[test]
fn precise_firing_suppresses_later_rungs() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let (conn, staged) = build(dir.path());
    let out = recall(&conn, &staged, "uniquesym", None, 10).expect("recall");
    assert_eq!(out.rung, Some(super::recall::Rung::Precise));
    assert_eq!(out.attempted, vec![super::recall::Rung::Precise]);
    assert_eq!(out.hits.len(), 1);
    assert_eq!(out.hits[0].id, "app.rs\u{0}uniquesym\u{0}1");
}

#[test]
fn phrase_fires_after_precise_abstains() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let (conn, staged) = build(dir.path());
    let out = recall(&conn, &staged, "keeper wicket", None, 10).expect("recall");
    assert_eq!(out.rung, Some(super::recall::Rung::Phrase));
    assert_eq!(
        out.attempted,
        vec![super::recall::Rung::Precise, super::recall::Rung::Phrase]
    );
    assert!(!out.hits.is_empty());
}

#[test]
fn vector_fires_only_with_a_query_vector() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let (conn, staged) = build(dir.path());
    let out = recall(&conn, &staged, "zzzqqq", None, 10).expect("recall");
    assert!(out.hits.is_empty());
    assert_eq!(
        out.attempted,
        vec![super::recall::Rung::Precise, super::recall::Rung::Phrase]
    );
    let (conn, staged) = backfilled(dir.path());
    let vector = vec![0.1f32; 8];
    let out = recall(&conn, &staged, "zzzqqq", Some(&vector), 10).expect("recall");
    assert_eq!(out.rung, Some(super::recall::Rung::Vector));
    assert!(!out.hits.is_empty(), "pre-gate vector ranks everything");
}

#[test]
fn empty_query_abstains_everywhere() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let (conn, staged) = build(dir.path());
    let out = recall(&conn, &staged, "   ", Some(&[0.1f32; 8]), 10).expect("recall");
    assert!(out.hits.is_empty());
    assert!(out.attempted.is_empty());
    assert_eq!(out.rung, None);
}

#[test]
fn two_mid_ranks_beat_one_top_rank() {
    let routes = vec![
        RouteHits {
            route: Route::Lexical,
            ids: vec!["solo".to_string(), "duo".to_string()],
        },
        RouteHits {
            route: Route::Precise,
            ids: vec!["other".to_string(), "duo".to_string()],
        },
    ];
    let hits = fuse(&routes, RRF_K);
    assert_eq!(hits[0].id, "duo");
    let solo = 1.0 / (RRF_K + 1.0);
    let duo = 1.0 / (RRF_K + 2.0) + 1.0 / (RRF_K + 2.0);
    assert!(duo > solo);
    assert!((hits[0].score - duo).abs() < 1e-12);
}

#[test]
fn deep_vector_votes_drop_only_with_lexical_backing() {
    let mut deep: Vec<String> = (0..60).map(|i| format!("v{i:02}")).collect();
    deep.push("a".to_string());
    let backed = vec![
        RouteHits {
            route: Route::Lexical,
            ids: vec!["a".to_string()],
        },
        RouteHits {
            route: Route::Vector,
            ids: deep,
        },
    ];
    let hits = fuse(&backed, RRF_K);
    let backed_a = hits.iter().find(|hit| hit.id == "a").expect("a recalled");
    assert!(
        (backed_a.score - 1.0 / (RRF_K + 1.0)).abs() < 1e-12,
        "deep vector vote contributes nothing beside lexical backing"
    );
    assert!(
        hits.iter().any(|hit| hit.id == "v59"),
        "unbacked deep votes stay (fail-open for conceptual queries)"
    );
    let lone = vec![RouteHits {
        route: Route::Vector,
        ids: (0..60).map(|i| format!("v{i:02}")).collect(),
    }];
    let lone_hits = fuse(&lone, RRF_K);
    assert_eq!(lone_hits.len(), 60, "nothing else to back — kept");
}

#[test]
fn fusion_orders_by_score_then_id() {
    let routes = vec![
        RouteHits {
            route: Route::Lexical,
            ids: vec!["b".to_string(), "a".to_string()],
        },
        RouteHits {
            route: Route::Precise,
            ids: vec!["a".to_string(), "b".to_string()],
        },
    ];
    let hits = fuse(&routes, RRF_K);
    assert_eq!(hits[0].id, "a");
    assert_eq!(hits[1].id, "b");
    assert_eq!(hits[0].rank, 1);
    assert_eq!(hits[1].rank, 2);
}

#[test]
fn limit_truncates_after_fusion() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let (conn, staged) = build(dir.path());
    let out = recall(&conn, &staged, "keeper wicket", None, 1).expect("recall");
    assert_eq!(out.hits.len(), 1);
}

use super::recall::{RecallConfig, recall_with};

fn plural_fixture(root: &Path) {
    std::fs::write(root.join("app.rs"), "fn file() {}\nfn keeper() {}\n").expect("write");
}

fn plural_build(root: &Path) -> (rusqlite::Connection, super::vectors::Memtable) {
    let plugins = super::extract::plugins();
    let text = std::fs::read_to_string(root.join("app.rs")).expect("read");
    let table = super::extract::extract_file(&plugins, "app.rs", &text)
        .expect("extract")
        .expect("claimed");
    let db = root.join("index.db");
    super::index::build_index(&db, root, &[("app.rs".to_string(), table)], &[]).expect("build");
    (
        super::index::open_readonly(&db).expect("open"),
        super::vectors::Memtable::default(),
    )
}

#[test]
fn recall_with_full_matches_recall() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let (conn, staged) = build(dir.path());
    for query in ["uniquesym", "keeper wicket", "zzzqqq", "   "] {
        let base = recall(&conn, &staged, query, None, 10).expect("recall");
        let full =
            recall_with(&conn, &staged, query, None, 10, RecallConfig::Full).expect("recall_with");
        assert_eq!(base.rung, full.rung, "{query}");
        assert_eq!(base.attempted, full.attempted, "{query}");
        assert_eq!(
            base.hits.iter().map(|hit| &hit.id).collect::<Vec<_>>(),
            full.hits.iter().map(|hit| &hit.id).collect::<Vec<_>>(),
            "{query}"
        );
    }
}

#[test]
fn precise_only_never_reaches_the_phrase_rung() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let (conn, staged) = build(dir.path());
    // "keeper wicket" abstains precise (no such symbol) but fires
    // phrase on the shipped ladder; precise-only must stay empty.
    let out = recall_with(
        &conn,
        &staged,
        "keeper wicket",
        None,
        10,
        RecallConfig::PreciseOnly,
    )
    .expect("recall");
    assert_eq!(out.attempted, vec![super::recall::Rung::Precise]);
    assert!(out.hits.is_empty());
}

#[test]
fn phrase_only_never_consults_verbs() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let (conn, staged) = build(dir.path());
    // "uniquesym" would fire precise; phrase-only must skip it even
    // though the symbol exists.
    let out = recall_with(
        &conn,
        &staged,
        "uniquesym",
        None,
        10,
        RecallConfig::PhraseOnly,
    )
    .expect("recall");
    assert_eq!(out.attempted, vec![super::recall::Rung::Phrase]);
}

#[test]
fn lemma_off_uses_surface_groups() {
    let dir = tempfile::tempdir().expect("tempdir");
    plural_fixture(dir.path());
    let (conn, staged) = plural_build(dir.path());
    // "KEEPER" abstains precise (exact match is case-sensitive)
    // but the surface group ["keeper"] still recalls the fragment.
    // Wire proof, independent of engine deltas: LemmaOff hits equal
    // the direct surface-groups search fused once, and the attempted
    // trail shows precise ran first and abstained.
    let groups = super::lemma::surface_groups("KEEPER");
    assert_eq!(groups, vec![vec!["keeper".to_string()]]);
    let rows =
        super::index::search_expanded(&conn, &groups, &[], 10, &super::index::SearchFilter::all())
            .expect("search");
    assert!(!rows.is_empty(), "surface keeper must recall");
    let expected = super::recall::fuse(
        &[RouteHits {
            route: Route::Lexical,
            ids: rows.into_iter().map(|hit| hit.id).collect(),
        }],
        super::recall::RRF_K,
    );
    let out =
        recall_with(&conn, &staged, "KEEPER", None, 10, RecallConfig::LemmaOff).expect("recall");
    assert_eq!(
        out.attempted,
        vec![super::recall::Rung::Precise, super::recall::Rung::Phrase]
    );
    assert_eq!(
        out.hits.iter().map(|hit| &hit.id).collect::<Vec<_>>(),
        expected.iter().map(|hit| &hit.id).collect::<Vec<_>>()
    );
}

#[test]
fn lemma_off_drops_inflected_only_matches() {
    let dir = tempfile::tempdir().expect("tempdir");
    plural_fixture(dir.path());
    let (conn, staged) = plural_build(dir.path());
    // "files" is not a symbol (precise abstains); the full ladder
    // recalls `file` through the lemma variant, surface-only must
    // not bridge the inflection.
    let full = recall_with(&conn, &staged, "files", None, 10, RecallConfig::Full).expect("recall");
    assert!(!full.hits.is_empty(), "full ladder bridges files→file");
    let off =
        recall_with(&conn, &staged, "files", None, 10, RecallConfig::LemmaOff).expect("recall");
    assert!(off.hits.is_empty(), "surface-only must not bridge");
}

#[test]
fn no_fusion_runs_unsuppressed_and_fuses_the_union() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let (conn, staged) = build(dir.path());
    // "uniquesym" fires precise; suppression off means phrase runs
    // anyway and the union fuses once.
    let out =
        recall_with(&conn, &staged, "uniquesym", None, 10, RecallConfig::FuseAll).expect("recall");
    assert_eq!(
        out.attempted,
        vec![super::recall::Rung::Precise, super::recall::Rung::Phrase]
    );
    let precise_ids: Vec<String> = super::verbs::symbol(&conn, "uniquesym")
        .expect("verbs")
        .into_iter()
        .map(|hit| hit.id)
        .collect();
    let phrase_rows = super::index::search_expanded(
        &conn,
        &super::lemma::lemma_groups("uniquesym"),
        &[],
        10,
        &super::index::SearchFilter::all(),
    )
    .expect("search");
    let expected = super::recall::fuse(
        &[
            RouteHits {
                route: Route::Precise,
                ids: precise_ids,
            },
            RouteHits {
                route: Route::Lexical,
                ids: phrase_rows.into_iter().map(|hit| hit.id).collect(),
            },
        ],
        super::recall::RRF_K,
    );
    assert_eq!(
        out.hits.iter().map(|hit| &hit.id).collect::<Vec<_>>(),
        expected.iter().map(|hit| &hit.id).collect::<Vec<_>>()
    );
}

#[test]
fn fuse_all_agrees_with_ladder_on_a_single_rung() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let (conn, staged) = build(dir.path());
    // Precise abstains, so only phrase posts: fusion over one route
    // is the ladder result.
    let ladder = recall_with(
        &conn,
        &staged,
        "keeper wicket",
        None,
        10,
        RecallConfig::Full,
    )
    .expect("recall");
    let fused = recall_with(
        &conn,
        &staged,
        "keeper wicket",
        None,
        10,
        RecallConfig::FuseAll,
    )
    .expect("recall");
    assert_eq!(
        ladder.hits.iter().map(|hit| &hit.id).collect::<Vec<_>>(),
        fused.hits.iter().map(|hit| &hit.id).collect::<Vec<_>>()
    );
}

#[test]
fn ablation_runs_are_deterministic() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let (conn, staged) = build(dir.path());
    for config in [
        RecallConfig::Full,
        RecallConfig::PreciseOnly,
        RecallConfig::PhraseOnly,
        RecallConfig::LemmaOff,
        RecallConfig::FuseAll,
    ] {
        let first = recall_with(&conn, &staged, "keeper wicket", None, 10, config).expect("recall");
        let second =
            recall_with(&conn, &staged, "keeper wicket", None, 10, config).expect("recall");
        assert_eq!(
            first.hits.iter().map(|hit| &hit.id).collect::<Vec<_>>(),
            second.hits.iter().map(|hit| &hit.id).collect::<Vec<_>>(),
            "{config:?}"
        );
    }
}

fn overlap_scored(id: &str, score: f64, rank: usize) -> super::recall::RecallHit {
    super::recall::RecallHit {
        id: id.to_string(),
        score,
        rank,
        routes: vec![super::recall::Route::Lexical],
    }
}

fn overlap_id(conn: &rusqlite::Connection, name: &str) -> String {
    super::verbs::symbol(conn, name)
        .expect("symbols")
        .into_iter()
        .find(|hit| hit.name == name)
        .expect("symbol present")
        .id
}

#[test]
fn edge_overlap_promotes_query_named_edges() {
    // keeper calls wicket: the query naming wicket promotes the
    // caller holding that edge; the query naming keeper promotes
    // the callee named by it. Edge text never enters: only calls
    // rows count.
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let (conn, _) = build(dir.path());
    let keeper = overlap_scored(&overlap_id(&conn, "keeper"), 1.0, 1);
    let wicket = overlap_scored(&overlap_id(&conn, "wicket"), 1.0, 2);
    let (hits, report) = super::recall::promote_edge_overlap(&conn, "wicket", vec![keeper, wicket])
        .expect("promote");
    assert_eq!(hits[0].id, overlap_id(&conn, "keeper"));
    assert_eq!(report.promoted, 1);
    let keeper = overlap_scored(&overlap_id(&conn, "keeper"), 1.0, 1);
    let wicket = overlap_scored(&overlap_id(&conn, "wicket"), 1.0, 2);
    let (hits, _) = super::recall::promote_edge_overlap(&conn, "keeper", vec![keeper, wicket])
        .expect("promote");
    assert_eq!(hits[0].id, overlap_id(&conn, "wicket"));
}

#[test]
fn edge_overlap_is_a_permutation_and_empty_safe() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let (conn, _) = build(dir.path());
    let (hits, report) =
        super::recall::promote_edge_overlap(&conn, "wicket", Vec::new()).expect("promote");
    assert!(hits.is_empty());
    assert_eq!(report.examined, 0);
    assert_eq!(report.promoted, 0);
    let keeper = overlap_scored(&overlap_id(&conn, "keeper"), 0.5, 1);
    let plain = overlap_scored(&overlap_id(&conn, "uniquesym"), 1.0, 2);
    let (hits, _) =
        super::recall::promote_edge_overlap(&conn, "wicket", vec![keeper, plain]).expect("promote");
    let mut ids: Vec<&str> = hits.iter().map(|hit| hit.id.as_str()).collect();
    ids.sort_unstable();
    let keeper_id = overlap_id(&conn, "keeper");
    let plain_id = overlap_id(&conn, "uniquesym");
    let mut want = vec![keeper_id.as_str(), plain_id.as_str()];
    want.sort_unstable();
    assert_eq!(ids, want, "promotion reorders, never drops");
    assert_eq!(hits[0].id, overlap_id(&conn, "keeper"));
}

#[test]
fn fuse_all_with_no_query_vector_never_attempts_vector() {
    let dir = tempfile::tempdir().expect("tempdir");
    super::perf::gen_corpus(dir.path(), 7, 12).expect("gen");
    let state = tempfile::tempdir().expect("tempdir");
    let rt = fluent_concurrency::tokio_runtime();
    let caps = fluent_wvr::CapabilitySet::new();
    let report = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt")
        .block_on(super::sync::run_sync(dir.path(), state.path(), rt, &caps))
        .expect("sync");
    assert!(report.files_seen > 0);
    let conn =
        super::index::open_readonly(&state.path().join(super::index::INDEX_FILE)).expect("open");
    let staged = super::vectors::Memtable::default();
    for config in [
        super::recall::RecallConfig::Full,
        super::recall::RecallConfig::FuseAll,
    ] {
        let out = super::recall::recall_with(&conn, &staged, "bump value", None, 10, config)
            .expect("recall");
        assert!(
            !out.attempted.contains(&super::recall::Rung::Vector),
            "{config:?} with no query vector never attempts Vector"
        );
    }
}

#[test]
fn with_doc_suppresses_doc_behind_precise() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let (conn, staged) = build(dir.path());
    let out = recall_with(
        &conn,
        &staged,
        "uniquesym",
        None,
        10,
        super::recall::RecallConfig::WithDoc,
    )
    .expect("recall");
    assert_eq!(out.attempted, vec![super::recall::Rung::Precise]);
    assert_eq!(out.rung, Some(super::recall::Rung::Precise));
    assert!(
        !out.attempted.contains(&super::recall::Rung::Doc),
        "exact answers never wait behind prose"
    );
}

#[test]
fn doc_confined_recall_is_a_subset_of_phrase_recall() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let (conn, _) = build(dir.path());
    for query in ["keeper wicket", "loads the thing", "zzzqqq"] {
        let groups = super::lemma::lemma_groups(query);
        let cjk = common_core::string::cjk_bigrams(query);
        let phrase = super::index::search_expanded(
            &conn,
            &groups,
            &cjk,
            10,
            &super::index::SearchFilter::all(),
        )
        .expect("phrase");
        let doc = super::index::search_expanded_doc(
            &conn,
            &groups,
            &cjk,
            10,
            &super::index::SearchFilter::all(),
        )
        .expect("doc");
        let phrase_ids: std::collections::BTreeSet<String> =
            phrase.into_iter().map(|hit| hit.id).collect();
        for hit in doc {
            assert!(
                phrase_ids.contains(&hit.id),
                "doc-confined adds no recall beyond phrase with the same expansion"
            );
        }
    }
}
