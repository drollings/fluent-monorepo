//! Recall-ladder tests: rung suppression by design, abstain
//! cascades, fusion arithmetic, deep-vector floors, and per-route
//! tripwires. Hermetic: tempdirs, stub vectors, no model.

use super::recall::{fuse, recall, Route, RouteHits, RRF_K};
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
