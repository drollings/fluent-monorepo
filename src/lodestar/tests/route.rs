//! Intent-routed recall: caller-seeking serves the verbs callers
//! path, definition-seeking serves symbol lookup, everything else
//! runs the ordered ladder. Hermetic fixtures, no network, no model.

use super::route::{route, ServedRoute};
use super::recall::{RecallConfig, Rung};

fn fixture_db(dir: &std::path::Path) {
    std::fs::write(dir.join("a.rs"), "fn alpha() -> u64 {\n    1\n}\n").expect("write");
    std::fs::write(
        dir.join("b.rs"),
        "fn beta() -> u64 {\n    alpha()\n}\nfn gamma() -> u64 {\n    0\n}\n",
    )
    .expect("write");
    let db = dir.join("index.db");
    let plugins = super::extract::plugins();
    let mut upserts = Vec::new();
    for rel in ["a.rs", "b.rs"] {
        let text = std::fs::read_to_string(dir.join(rel)).expect("read");
        let table = super::extract::extract_file(&plugins, rel, &text)
            .expect("extract")
            .expect("claimed");
        upserts.push((rel.to_string(), table));
    }
    super::index::build_index(&db, dir, &upserts, &[]).expect("build");
}

fn routed(dir: &std::path::Path, query: &str) -> super::route::RoutedRecall {
    let conn = super::index::open_readonly(&dir.join("index.db")).expect("open");
    let staged = super::vectors::Memtable::default();
    route(&conn, &staged, query, None, 10, RecallConfig::Full).expect("route")
}

fn paths(dir: &std::path::Path, routed: &super::route::RoutedRecall) -> Vec<String> {
    let conn = super::index::open_readonly(&dir.join("index.db")).expect("open");
    let mut out = Vec::new();
    for hit in &routed.output.hits {
        let path: String = conn
            .query_row("SELECT file_path FROM fragments WHERE id = ?1", [&hit.id], |row| {
                row.get(0)
            })
            .expect("path");
        if !out.contains(&path) {
            out.push(path);
        }
    }
    out
}

#[test]
fn caller_seeking_serves_caller_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture_db(dir.path());
    let routed = routed(dir.path(), "callers of alpha");
    assert_eq!(
        routed.route,
        ServedRoute::VerbsCaller {
            target: "alpha".to_string()
        },
        "caller-seeking steers to verbs"
    );
    let files = paths(dir.path(), &routed);
    assert!(files.contains(&"b.rs".to_string()), "caller file served: {files:?}");
    assert!(
        !files.contains(&"a.rs".to_string()),
        "callee definition is not a caller: {files:?}"
    );
}

#[test]
fn definition_seeking_serves_definitions() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture_db(dir.path());
    let routed = routed(dir.path(), "where is beta defined");
    assert_eq!(
        routed.route,
        ServedRoute::VerbsSymbol {
            target: "beta".to_string()
        },
        "definition-seeking steers to symbol lookup"
    );
    let files = paths(dir.path(), &routed);
    assert_eq!(files, vec!["b.rs".to_string()]);
}

#[test]
fn unresolvable_target_falls_back_to_ladder() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture_db(dir.path());
    for query in ["callers of nosuch", "where is nosuch defined"] {
        let routed = routed(dir.path(), query);
        assert_eq!(
            routed.route,
            ServedRoute::Ladder,
            "{query} has no symbol: ladder serves"
        );
    }
}

#[test]
fn uncalled_symbol_serves_definition() {
    // Nobody calls gamma, but gamma resolves: the router serves
    // the definition instead of ladder junk — an exact answer
    // about the asked subject beats a fuzzy guess. The gate
    // still filters; starvation still falls back.
    let dir = tempfile::tempdir().expect("tempdir");
    fixture_db(dir.path());
    let routed = routed(dir.path(), "callers of gamma");
    assert_eq!(
        routed.route,
        ServedRoute::VerbsSymbol {
            target: "gamma".to_string()
        },
        "resolved but uncalled serves its definition"
    );
    let files = paths(dir.path(), &routed);
    assert_eq!(files, vec!["b.rs".to_string()]);
}

#[test]
fn unknown_and_conceptual_use_ladder() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture_db(dir.path());
    for query in ["x = y + 1", "how does beta work"] {
        let routed = routed(dir.path(), query);
        assert_eq!(routed.route, ServedRoute::Ladder, "{query} stays on ladder");
    }
}

#[test]
fn module_level_caller_without_fragment_is_skipped() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), "fn alpha() -> u64 {\n    1\n}\n").expect("write");
    std::fs::write(dir.path().join("c.py"), "alpha()\n").expect("write");
    let db = dir.path().join("index.db");
    let plugins = super::extract::plugins();
    let mut upserts = Vec::new();
    for rel in ["a.rs", "c.py"] {
        let text = std::fs::read_to_string(dir.path().join(rel)).expect("read");
        if let Some(table) = super::extract::extract_file(&plugins, rel, &text).expect("extract") {
            upserts.push((rel.to_string(), table));
        }
    }
    super::index::build_index(&db, dir.path(), &upserts, &[]).expect("build");
    let conn = super::index::open_readonly(&db).expect("open");
    let staged = super::vectors::Memtable::default();
    let routed = route(&conn, &staged, "callers of alpha", None, 10, RecallConfig::Full)
        .expect("route");
    assert_eq!(
        routed.route,
        ServedRoute::Ladder,
        "no mappable caller fragment: ladder serves, never empty"
    );
}

#[test]
fn verb_hits_carry_verbs_rung_and_trail() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture_db(dir.path());
    let routed = routed(dir.path(), "callers of alpha");
    assert_eq!(routed.output.rung, Some(Rung::Verbs));
    assert_eq!(routed.output.attempted, vec![Rung::Verbs]);
    assert!(
        routed
            .output
            .hits
            .iter()
            .all(|hit| hit.routes == vec![super::recall::Route::Verbs]),
        "verb hits tag their route"
    );
}

fn strict_gate(query: &str) -> super::gate::RecallGate {
    let terms = common_core::string::fts_match_tokens(query);
    super::gate::policy_for_surface(terms.len(), super::gate::Surface::Search)
}

fn gated(
    dir: &std::path::Path,
    query: &str,
) -> super::route::GatedRecall {
    let conn = super::index::open_readonly(&dir.join("index.db")).expect("open");
    let staged = super::vectors::Memtable::default();
    let gate = strict_gate(query);
    super::route::route_gated(&conn, &staged, query, None, 10, RecallConfig::Full, &gate)
        .expect("route_gated")
}

#[test]
fn kept_verbs_arm_serves_without_fallback() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture_db(dir.path());
    let gated = gated(dir.path(), "callers of alpha");
    assert_eq!(
        gated.routed.route,
        ServedRoute::VerbsCaller {
            target: "alpha".to_string()
        }
    );
    assert!(!gated.kept.is_empty(), "gate keeps the verbs arm");
}

#[test]
fn starved_verbs_arm_falls_back_to_ladder() {
    let dir = tempfile::tempdir().expect("tempdir");
    fixture_db(dir.path());
    // The verbs arm fires (symbol resolves) but a floor nothing
    // can meet starves it: the gated route replays the ladder arm
    // instead of serving an empty verbs answer.
    let conn = super::index::open_readonly(&dir.path().join("index.db")).expect("open");
    let staged = super::vectors::Memtable::default();
    let steered = super::route::route(
        &conn,
        &staged,
        "where is beta defined",
        None,
        10,
        RecallConfig::Full,
    )
    .expect("route");
    assert_eq!(
        steered.route,
        ServedRoute::VerbsSymbol {
            target: "beta".to_string()
        },
        "verbs arm fires before gating"
    );
    let starve = super::gate::RecallGate {
        min_matched_terms: 99,
        vector_margin: 1.0,
        fail_open: false,
    };
    let gated = super::route::route_gated(
        &conn,
        &staged,
        "where is beta defined",
        None,
        10,
        RecallConfig::Full,
        &starve,
    )
    .expect("route_gated");
    assert_eq!(
        gated.routed.route,
        ServedRoute::Ladder,
        "starved verbs arm replays the ladder arm"
    );
}

#[test]
fn near_miss_queries_serve_empty() {
    // Expanded control-silence suite: plausible-but-absent symbols,
    // off-by-one names, and wrong-case lookups serve empty — the
    // fallback ladder finds no content grounding and the strict
    // floor drops frame-only overlap. Silence, never junk.
    let dir = tempfile::tempdir().expect("tempdir");
    fixture_db(dir.path());
    for query in [
        "where is nosuchsymbol defined",
        "callers of nosuchfunction",
        "where is beta_gamma defined",
        "callers of alph",
        "what does nosuchfn do",
        "define vaporware",
    ] {
        let gated = gated(dir.path(), query);
        assert!(
            gated.kept.is_empty(),
            "near-miss stays silent: {query:?} kept {:?}",
            gated.kept.iter().map(|hit| &hit.id).collect::<Vec<_>>()
        );
    }
}

#[test]
fn uncalled_symbol_serves_no_junk() {
    // Gamma exists but nobody calls it: the verbs arm serves its
    // definition, and whatever the gate keeps must come from the
    // fixture files — the gate may keep the definition it
    // grounds, never a stranger.
    let dir = tempfile::tempdir().expect("tempdir");
    fixture_db(dir.path());
    let gated = gated(dir.path(), "callers of gamma");
    assert_eq!(
        gated.routed.route,
        ServedRoute::VerbsSymbol {
            target: "gamma".to_string()
        }
    );
    let conn = super::index::open_readonly(&dir.path().join("index.db")).expect("open");
    for hit in &gated.kept {
        let path: String = conn
            .query_row("SELECT file_path FROM fragments WHERE id = ?1", [&hit.id], |row| {
                row.get(0)
            })
            .expect("path");
        assert!(
            path == "a.rs" || path == "b.rs",
            "kept stays inside the fixture: {path}"
        );
    }
}

fn const_mod_db(dir: &std::path::Path) {
    std::fs::write(
        dir.join("a.rs"),
        "pub const MAX: u64 = 1;\npub mod helpers;\nfn user() -> u64 {\n    MAX\n}\n",
    )
    .expect("write");
    let db = dir.join("index.db");
    let plugins = super::extract::plugins();
    let text = std::fs::read_to_string(dir.join("a.rs")).expect("read");
    let table = super::extract::extract_file(&plugins, "a.rs", &text)
        .expect("extract")
        .expect("claimed");
    super::index::build_index(&db, dir, &[("a.rs".to_string(), table)], &[]).expect("build");
}

#[test]
fn definition_seeking_serves_const_and_module() {
    let dir = tempfile::tempdir().expect("tempdir");
    const_mod_db(dir.path());
    for (query, target) in [
        ("where is MAX defined", "MAX"),
        ("where is helpers defined", "helpers"),
    ] {
        let routed = routed(dir.path(), query);
        assert_eq!(
            routed.route,
            ServedRoute::VerbsSymbol {
                target: target.to_string()
            },
            "{query} steers to the definition"
        );
        assert_eq!(paths(dir.path(), &routed), vec!["a.rs".to_string()]);
    }
}

fn overlap_db(dir: &std::path::Path) {
    std::fs::write(
        dir.join("auth.rs"),
        "/// Seals a credential with a one-way hash.\nfn seal_credential() -> String {\n    hash_secret()\n}\n/// One-way hash of the login secret.\nfn hash_secret() -> String {\n    \"sealed:\".to_string()\n}\n/// Grants an access token after sealing the credential.\nfn grant_token() -> String {\n    seal_credential();\n    \"token\".to_string()\n}\n",
    )
    .expect("write");
    std::fs::write(
        dir.join("store.rs"),
        "/// Persists the login session for the next visit.\nfn save_session() -> u64 {\n    seal_credential();\n    1\n}\n/// Loads the persisted session back.\nfn load_session() -> u64 {\n    save_session();\n    0\n}\n",
    )
    .expect("write");
    std::fs::write(dir.join("main.rs"), "fn main() {\n    save_session();\n}\n").expect("write");
    std::fs::write(
        dir.join("notes.md"),
        "# Session notes\nSessions persist via save_session after login. Callers invoke\nsave_session, which seals each credential before granting tokens.\n",
    )
    .expect("write");
    std::fs::write(
        dir.join("parse.py"),
        "def parse_links(text):\n    return fetch_page(text)\n\ndef fetch_page(url):\n    return url\n\ndef crawl(seed):\n    return fetch_page(seed)\n",
    )
    .expect("write");
    let plugins = super::extract::plugins();
    let mut upserts = Vec::new();
    for rel in ["auth.rs", "store.rs", "main.rs", "notes.md", "parse.py"] {
        let text = std::fs::read_to_string(dir.join(rel)).expect("read");
        let table = super::extract::extract_file(&plugins, rel, &text)
            .expect("extract")
            .expect("claimed");
        upserts.push((rel.to_string(), table));
    }
    super::index::build_index(&dir.join("index.db"), dir, &upserts, &[]).expect("build");
}

fn overlap_top(dir: &std::path::Path, query: &str) -> Option<String> {
    gated(dir, query).kept.into_iter().next().map(|hit| hit.id)
}

fn overlap_id(dir: &std::path::Path, name: &str) -> String {
    let conn = super::index::open_readonly(&dir.join("index.db")).expect("open");
    super::verbs::symbol(&conn, name)
        .expect("symbols")
        .into_iter()
        .find(|hit| hit.name == name)
        .expect("symbol present")
        .id
}

#[test]
fn near_miss_battery_correct_or_silent() {
    // Twenty near-miss queries over one call graph: eight
    // plausible-but-absent (silence counts), twelve answerable
    // (only a top-1 golden counts — an honest abstention on an
    // answerable query is a miss here, never gamed into a pass).
    // Bar: baseline + 2 conversions of buried goldens to top-1,
    // silence held throughout.
    let dir = tempfile::tempdir().expect("tempdir");
    overlap_db(dir.path());
    let silent = [
        "where is nosuchsymbol defined",
        "callers of nosuchfunction",
        "where is beta_gamma defined",
        "callers of alph",
        "what does nosuchfn do",
        "define vaporware",
        "who calls ghostfn",
        "where is quantum_flux defined",
    ];
    let mut score = 0usize;
    for query in silent {
        if overlap_top(dir.path(), query).is_none() {
            score += 1;
        }
    }
    // Caller-seeking rows accept any true caller at top-1: serving
    // a verified caller of the asked symbol is a correct answer,
    // whichever one ranks first.
    let answerable: [(&str, &[&str]); 12] = [
        ("which functions call seal_credential", &["grant_token", "save_session"]),
        ("which functions call save_session", &["main", "load_session"]),
        ("which functions call hash_secret", &["seal_credential"]),
        ("which functions call fetch_page", &["parse_links", "crawl"]),
        ("how are login sessions persisted", &["save_session"]),
        ("how are access tokens granted", &["grant_token"]),
        ("what seals a credential", &["seal_credential"]),
        ("where are anchor links extracted", &["parse_links"]),
        ("grant_token", &["grant_token"]),
        ("save_session", &["save_session"]),
        ("Sessions persist via save_session", &["save_session"]),
        ("Seals a credential with a one-way hash", &["seal_credential"]),
    ];
    for (query, goldens) in answerable {
        let top = overlap_top(dir.path(), query);
        let want: Vec<String> = goldens
            .iter()
            .map(|name| overlap_id(dir.path(), name))
            .collect();
        if top.as_deref().is_some_and(|top| want.iter().any(|id| id == top)) {
            score += 1;
        }
    }
    assert!(score >= 15, "near-miss correct-or-silent {score}/20");
}

