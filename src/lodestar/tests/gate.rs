//! Gate tests: keep-all default, term-floor grounding (never
//! substring), camel-subtoken evidence, vector-margin narrowing,
//! fail-open vs strict abstention, and one policy home per surface.
//! Hermetic: tempdirs, stub vectors, no model.

use super::gate::{RecallGate, Surface, apply_gate, policy_for_surface, scaled_min_terms};
use super::recall::{RRF_K, RecallHit, Route, RouteHits, fuse};

fn fixture(root: &std::path::Path) {
    std::fs::write(
        root.join("app.rs"),
        "fn keeper() {\n    wicket();\n}\nfn wicket() {}\nfn zebra_crossing() {}\n",
    )
    .expect("write");
}

fn index_db(root: &std::path::Path) -> rusqlite::Connection {
    let plugins = super::extract::plugins();
    let text = std::fs::read_to_string(root.join("app.rs")).expect("read");
    let table = super::extract::extract_file(&plugins, "app.rs", &text)
        .expect("extract")
        .expect("claimed");
    let db = root.join("index.db");
    super::index::build_index(&db, root, &[("app.rs".to_string(), table)], &[]).expect("build");
    super::index::open_readonly(&db).expect("open")
}

fn recall_all(conn: &rusqlite::Connection, query: &str) -> Vec<RecallHit> {
    let out = super::recall::recall(conn, &super::vectors::Memtable::default(), query, None, 10)
        .expect("recall");
    assert_eq!(out.rung, Some(super::recall::Rung::Phrase));
    out.hits
}

#[test]
fn scaled_min_terms_halves_and_clamps() {
    assert_eq!(scaled_min_terms(0), 0);
    assert_eq!(scaled_min_terms(1), 1);
    assert_eq!(scaled_min_terms(2), 1);
    assert_eq!(scaled_min_terms(4), 2);
    assert_eq!(scaled_min_terms(6), 3);
    assert_eq!(scaled_min_terms(10), 3);
}

#[test]
fn one_policy_home_per_surface() {
    let search = policy_for_surface(4, Surface::Search);
    let mcp = policy_for_surface(4, Surface::Mcp);
    let vector = policy_for_surface(4, Surface::Vector);
    assert_eq!(search.min_matched_terms, 2);
    assert!(!search.fail_open);
    assert_eq!(mcp, search, "MCP runs strict like search");
    assert!(vector.fail_open, "vector stays fail-open");
    assert_eq!(vector.min_matched_terms, 2);
    assert_eq!(policy_for_surface(0, Surface::Search).min_matched_terms, 0);
    let keep = RecallGate::default();
    assert!(keep.is_keep_all());
}

#[test]
fn keep_all_default_passes_everything() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let conn = index_db(dir.path());
    let hits = recall_all(&conn, "keeper wicket");
    assert!(!hits.is_empty());
    let gate = RecallGate::default();
    let (kept, report) = apply_gate(&conn, hits.clone(), "keeper wicket", &gate).expect("gate");
    assert_eq!(kept.len(), hits.len());
    assert_eq!(report.dropped, 0);
}

#[test]
fn term_floor_drops_ungrounded_strict() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let conn = index_db(dir.path());
    let routes = vec![super::recall::RouteHits {
        route: super::recall::Route::Lexical,
        ids: vec![
            "app.rs\u{0}keeper\u{0}1".to_string(),
            "app.rs\u{0}wicket\u{0}4".to_string(),
            "app.rs\u{0}zebra_crossing\u{0}5".to_string(),
        ],
    }];
    let hits = super::recall::fuse(&routes, super::recall::RRF_K);
    assert_eq!(hits.len(), 3);
    let gate = RecallGate {
        min_matched_terms: 2,
        vector_margin: 1.0,
        fail_open: false,
        require_subject_naming: false,
    };
    let (kept, report) = apply_gate(&conn, hits, "keeper wicket", &gate).expect("gate");
    // keeper names both terms; wicket names itself, and since M31
    // its callers too — a denormalized caller link is grounding
    // evidence, not junk. zebra still drops: it names neither term.
    assert_eq!(report.dropped, 1);
    assert_eq!(kept.len(), 2);
    assert_eq!(kept[0].id.split('\0').nth(1).unwrap_or_default(), "keeper");
}

#[test]
fn fail_open_keeps_all_junk_set() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let conn = index_db(dir.path());
    let hits = recall_all(&conn, "keeper wicket");
    assert!(!hits.is_empty());
    let strict = RecallGate {
        min_matched_terms: 5,
        vector_margin: 1.0,
        fail_open: false,
        require_subject_naming: false,
    };
    let (emptied, _) = apply_gate(&conn, hits.clone(), "keeper wicket", &strict).expect("gate");
    assert!(emptied.is_empty(), "strict empties an all-junk set");
    let open = RecallGate {
        min_matched_terms: 5,
        vector_margin: 1.0,
        fail_open: true,
        require_subject_naming: false,
    };
    let (kept, report) = apply_gate(&conn, hits.clone(), "keeper wicket", &open).expect("gate");
    assert_eq!(kept.len(), hits.len());
    assert_eq!(report.dropped, 0);
}

#[test]
fn camel_subtokens_ground_without_substring() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("c.rs"),
        "fn loadStore() {}\nfn store() {}\n",
    )
    .expect("write");
    let plugins = super::extract::plugins();
    let text = std::fs::read_to_string(dir.path().join("c.rs")).expect("read");
    let table = super::extract::extract_file(&plugins, "c.rs", &text)
        .expect("extract")
        .expect("claimed");
    let db = dir.path().join("index.db");
    super::index::build_index(&db, dir.path(), &[("c.rs".to_string(), table)], &[]).expect("build");
    let conn = super::index::open_readonly(&db).expect("open");
    // Fused directly: FTS has no camel split, so recall alone would
    // never surface loadStore for "store" — the gate grounds what
    // recall (plus other routes) already surfaced.
    let routes = vec![super::recall::RouteHits {
        route: super::recall::Route::Lexical,
        ids: vec![
            "c.rs\u{0}loadStore\u{0}1".to_string(),
            "c.rs\u{0}store\u{0}2".to_string(),
        ],
    }];
    let hits = super::recall::fuse(&routes, super::recall::RRF_K);
    let gate = RecallGate {
        min_matched_terms: 1,
        vector_margin: 1.0,
        fail_open: false,
        require_subject_naming: false,
    };
    let (kept, _) = apply_gate(&conn, hits, "store", &gate).expect("gate");
    assert_eq!(kept.len(), 2, "camel split grounds loadStore");
    let routes = vec![super::recall::RouteHits {
        route: super::recall::Route::Lexical,
        ids: kept.into_iter().map(|hit| hit.id).collect(),
    }];
    let hits = super::recall::fuse(&routes, super::recall::RRF_K);
    let sub = apply_gate(
        &conn,
        hits,
        "loadst",
        &RecallGate {
            min_matched_terms: 1,
            vector_margin: 1.0,
            fail_open: false,
            require_subject_naming: false,
        },
    )
    .expect("gate");
    assert!(sub.0.is_empty(), "substring is not grounding");
}

#[test]
fn vector_margin_narrows_only_vector_hits() {
    let routes = vec![
        RouteHits {
            route: Route::Vector,
            ids: (0..10).map(|i| format!("v{i}")).collect(),
        },
        RouteHits {
            route: Route::Lexical,
            ids: vec!["lex".to_string()],
        },
    ];
    let hits = fuse(&routes, RRF_K);
    let best = hits
        .iter()
        .filter(|hit| hit.routes == [Route::Vector])
        .map(|hit| hit.score)
        .fold(f64::NEG_INFINITY, f64::max);
    let margin = (best - hits.last().map_or(0.0, |hit| hit.score)) / 2.0;
    assert!(margin > 0.0 && margin < 1.0);
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let conn = index_db(dir.path());
    let gate = RecallGate {
        min_matched_terms: 0,
        vector_margin: margin,
        fail_open: false,
        require_subject_naming: false,
    };
    let (kept, report) = apply_gate(&conn, hits, "keeper wicket", &gate).expect("gate");
    assert!(report.dropped > 0, "deep vector-only votes narrow");
    assert!(
        kept.iter().any(|hit| hit.id == "lex"),
        "lexical evidence never margins out"
    );
}

#[test]
fn empty_query_terms_keep_all() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let conn = index_db(dir.path());
    let hits = recall_all(&conn, "keeper wicket");
    let gate = RecallGate {
        min_matched_terms: 2,
        vector_margin: 0.0,
        fail_open: false,
        require_subject_naming: false,
    };
    let (kept, report) = apply_gate(&conn, hits.clone(), "!!!", &gate).expect("gate");
    assert_eq!(kept.len(), hits.len());
    assert_eq!(report.dropped, 0);
}

#[test]
fn whole_identifier_query_grounds_split_content() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let conn = index_db(dir.path());
    // `zebra_crossing` sits at line 5; the query side keeps the
    // identifier whole while content tokens split it — grounding
    // must compare atoms, or every exact snake_case hit drops.
    let routes = vec![RouteHits {
        route: Route::Precise,
        ids: vec!["app.rs\u{0}zebra_crossing\u{0}5".to_string()],
    }];
    let hits = fuse(&routes, RRF_K);
    let gate = policy_for_surface(2, Surface::Search);
    let (kept, report) = apply_gate(&conn, hits, "zebra_crossing", &gate).expect("gate");
    assert_eq!(
        kept.len(),
        1,
        "exact snake_case hit survives its own query (dropped={})",
        report.dropped
    );
}

#[test]
fn doc_grounded_hits_survive_the_term_floor() {
    // A hit whose only evidence lives in its doc comment still
    // grounds: the gate must see what retrieval matched, not a
    // subset of the columns.
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("app.rs"),
        "/// Loads the thing from disk.\nfn alpha() -> u64 {\n    1\n}\nfn bare() -> u64 {\n    2\n}\n",
    )
    .expect("write");
    let plugins = super::extract::plugins();
    let text = std::fs::read_to_string(dir.path().join("app.rs")).expect("read");
    let table = super::extract::extract_file(&plugins, "app.rs", &text)
        .expect("extract")
        .expect("claimed");
    let db = dir.path().join("index.db");
    super::index::build_index(&db, dir.path(), &[("app.rs".to_string(), table)], &[])
        .expect("build");
    let conn = super::index::open_readonly(&db).expect("open");
    let out = super::recall::recall(
        &conn,
        &super::vectors::Memtable::default(),
        "loads the thing",
        None,
        10,
    )
    .expect("recall");
    assert!(!out.hits.is_empty(), "phrase rung must fire on doc text");
    let gate = policy_for_surface(4, Surface::Search);
    let (kept, _) = apply_gate(&conn, out.hits, "loads the thing", &gate).expect("gate");
    assert!(!kept.is_empty(), "doc-grounded hits survive the floor");
    assert!(kept.iter().any(|hit| hit.id.contains("alpha")));
}

#[test]
fn floor_and_grounding_share_one_tokenization() {
    // A two-piece symbol grounds two atoms; the floor counts four
    // split terms and demands two. Term-counting drops the
    // definition its own arms serve; atom-counting keeps it.
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let conn = index_db(dir.path());
    let hits = vec![RecallHit {
        id: format!("app.rs\0zebra_crossing\0{}", 5),
        score: 1.0,
        rank: 1,
        routes: vec![Route::Verbs],
    }];
    let query = "where is zebra_crossing defined";
    let terms = common_core::string::fts_match_tokens(query);
    let gate = policy_for_surface(terms.len(), Surface::Search);
    let (kept, report) = apply_gate(&conn, hits, query, &gate).expect("gate");
    assert_eq!(report.dropped, 0, "one tokenization keeps its own");
    assert_eq!(kept.len(), 1);
}

#[test]
fn filler_atoms_never_ground() {
    // The keeper fragment shares only frame words with the query
    // ("where is it defined" shares only frame words with the
    // doc comment). Filler overlap is not evidence: the floor
    // must drop it even at one, or every question-shaped query
    // keeps its own echo.
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("app.rs"),
        "/// where is the thing defined\nfn keeper() {}\n",
    )
    .expect("write");
    let conn = index_db(dir.path());
    let id: String = conn
        .query_row(
            "SELECT id FROM fragments WHERE symbol_name = 'keeper'",
            [],
            |row| row.get(0),
        )
        .expect("keeper row");
    let hits = vec![RecallHit {
        id,
        score: 1.0,
        rank: 1,
        routes: vec![Route::Lexical],
    }];
    let gate = RecallGate {
        min_matched_terms: 1,
        vector_margin: 1.0,
        fail_open: false,
        require_subject_naming: false,
    };
    let (kept, report) = apply_gate(&conn, hits, "where is it defined", &gate).expect("gate");
    assert!(kept.is_empty(), "filler overlap keeps nothing");
    assert_eq!(report.dropped, 1);
}

#[test]
fn content_atoms_still_ground() {
    // Same fragment, content-bearing query: the symbol and the
    // doc noun ground it. Filler-blindness must not blind content.
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("app.rs"),
        "/// where is the thing defined\nfn keeper() {}\n",
    )
    .expect("write");
    let conn = index_db(dir.path());
    let id: String = conn
        .query_row(
            "SELECT id FROM fragments WHERE symbol_name = 'keeper'",
            [],
            |row| row.get(0),
        )
        .expect("keeper row");
    let hits = vec![RecallHit {
        id,
        score: 1.0,
        rank: 1,
        routes: vec![Route::Lexical],
    }];
    let gate = RecallGate {
        min_matched_terms: 1,
        vector_margin: 1.0,
        fail_open: false,
        require_subject_naming: false,
    };
    let (kept, report) = apply_gate(&conn, hits, "keeper thing", &gate).expect("gate");
    assert_eq!(kept.len(), 1);
    assert_eq!(report.dropped, 0);
}

fn hit_ids(conn: &rusqlite::Connection, symbols: &[&str]) -> Vec<RecallHit> {
    symbols
        .iter()
        .enumerate()
        .map(|(index, name)| {
            let id: String = conn
                .query_row(
                    "SELECT id FROM fragments WHERE symbol_name = ?1",
                    [*name],
                    |row| row.get(0),
                )
                .expect("symbol row");
            RecallHit {
                id,
                score: 1.0 / (index as f64 + 1.0),
                rank: index + 1,
                routes: vec![Route::Lexical],
            }
        })
        .collect()
}

#[test]
fn max_grounded_atoms_reports_the_strongest_hit() {
    // Keeper names both symbols (definition plus call), wicket
    // names one, zebra none of the query's: the set grounds two.
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let conn = index_db(dir.path());
    let hits = hit_ids(&conn, &["keeper", "wicket", "zebra_crossing"]);
    assert_eq!(
        super::gate::max_grounded_atoms(&conn, &hits, "keeper wicket").expect("max"),
        2
    );
    assert_eq!(
        super::gate::max_grounded_atoms(&conn, &[], "keeper wicket").expect("max"),
        0,
        "empty sets ground nothing"
    );
}

#[test]
fn grounded_atoms_name_content_without_filler() {
    let atoms = super::gate::grounded_atoms(
        "apply_scope_prior",
        "fn apply_scope_prior() { where is it }",
        "",
        &[
            "where".to_string(),
            "apply_scope_prior".to_string(),
            "defined".to_string(),
        ],
    );
    let atoms: Vec<String> = atoms.into_iter().collect();
    assert_eq!(
        atoms,
        vec![
            "apply".to_string(),
            "prior".to_string(),
            "scope".to_string()
        ]
    );
}

#[test]
fn rank_dropped_orders_by_grounding_and_caps() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), "fn alpha() -> u64 {\n    1\n}\n").expect("write");
    std::fs::write(dir.path().join("b.rs"), "fn beta() -> u64 {\n    2\n}\n").expect("write");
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
    let hits = super::index::search(&conn, "alpha beta", 10, &super::index::SearchFilter::all())
        .expect("search");
    assert!(!hits.is_empty());
    let recall_hits: Vec<super::recall::RecallHit> = hits
        .into_iter()
        .enumerate()
        .map(|(index, hit)| super::recall::RecallHit {
            id: hit.id,
            score: hit.score,
            rank: index + 1,
            routes: vec![super::recall::Route::Lexical],
        })
        .collect();
    let ranked = super::gate::rank_dropped(&conn, &recall_hits, "alpha beta", 1);
    assert!(ranked.len() <= 1);
    assert!(super::gate::rank_dropped(&conn, &[], "alpha beta", 3).is_empty());
    assert!(super::gate::rank_dropped(&conn, &recall_hits, "", 3).is_empty());
    assert!(super::gate::rank_dropped(&conn, &recall_hits, "alpha beta", 0).is_empty());
}

#[test]
fn subject_atoms_fall_back_past_filler_targets() {
    let expanded = super::lemma::expanded_terms("which functions call seal_credential");
    assert_eq!(
        super::gate::subject_atoms("which functions call seal_credential", Some("which")),
        expanded,
        "frame-word targets are never subjects"
    );
    assert_eq!(
        super::gate::subject_atoms("what seals a credential", Some("a")),
        super::lemma::expanded_terms("what seals a credential"),
    );
    assert_eq!(
        super::gate::subject_atoms("callers of seal_credential", Some("seal_credential")),
        vec!["credential".to_string(), "seal".to_string()],
    );
    assert_eq!(
        super::gate::subject_atoms("grant_token", None),
        super::lemma::expanded_terms("grant_token"),
    );
    assert!(super::gate::subject_atoms("", None).is_empty());
}

fn naming_hits() -> Vec<RecallHit> {
    let routes = vec![super::recall::RouteHits {
        route: super::recall::Route::Lexical,
        ids: vec![
            "app.rs\u{0}keeper\u{0}1".to_string(),
            "app.rs\u{0}wicket\u{0}4".to_string(),
            "app.rs\u{0}zebra_crossing\u{0}5".to_string(),
        ],
    }];
    super::recall::fuse(&routes, super::recall::RRF_K)
}

fn naming_gate() -> RecallGate {
    RecallGate {
        min_matched_terms: 0,
        vector_margin: 1.0,
        fail_open: false,
        require_subject_naming: true,
    }
}

#[test]
fn naming_pass_empties_nameless_kept_sets() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let conn = index_db(dir.path());
    let hits = naming_hits();
    assert_eq!(hits.len(), 3);
    // Keeper names wicket through its verified caller edge;
    // wicket names itself; zebra names nothing — but the pass is
    // set-level (abstain only when nothing names), never per-hit
    // filtering, so the mixed set flows unchanged.
    let (kept, report) = super::gate::apply_naming_abstention(
        &conn,
        hits,
        "keeper wicket",
        Some("wicket"),
        &naming_gate(),
    )
    .expect("naming");
    assert!(!report.abstained);
    assert_eq!(report.naming, 2);
    assert_eq!(kept.len(), 3);
    // Only the unnamed hit alone: the set empties honestly.
    let solo = vec![naming_hits().pop().expect("zebra")];
    let (kept, report) = super::gate::apply_naming_abstention(
        &conn,
        solo,
        "keeper wicket",
        Some("wicket"),
        &naming_gate(),
    )
    .expect("naming");
    assert!(kept.is_empty());
    assert!(report.abstained);
    assert_eq!(report.examined, 1);
}

#[test]
fn naming_pass_disabled_replays() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture(dir.path());
    let conn = index_db(dir.path());
    let hits = naming_hits();
    let (kept, report) = super::gate::apply_naming_abstention(
        &conn,
        hits.clone(),
        "keeper wicket",
        Some("wicket"),
        &RecallGate::default(),
    )
    .expect("naming");
    assert_eq!(kept.len(), hits.len(), "disabled replays byte-identically");
    assert!(!report.abstained);
}
