//! Intent-routed recall: caller-seeking serves the verbs callers
//! path, definition-seeking serves symbol lookup, everything else
//! runs the ordered ladder. Hermetic fixtures, no network, no model.

use super::recall::{RecallConfig, Rung};
use super::route::{ServedRoute, route};
use std::fmt::Write as _;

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
            .query_row(
                "SELECT file_path FROM fragments WHERE id = ?1",
                [&hit.id],
                |row| row.get(0),
            )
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
    assert!(
        files.contains(&"b.rs".to_string()),
        "caller file served: {files:?}"
    );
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
    let routed = route(
        &conn,
        &staged,
        "callers of alpha",
        None,
        10,
        RecallConfig::Full,
    )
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

fn gated(dir: &std::path::Path, query: &str) -> super::route::GatedRecall {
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
        require_subject_naming: false,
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
            .query_row(
                "SELECT file_path FROM fragments WHERE id = ?1",
                [&hit.id],
                |row| row.get(0),
            )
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
        (
            "which functions call seal_credential",
            &["grant_token", "save_session"],
        ),
        (
            "which functions call save_session",
            &["main", "load_session"],
        ),
        ("which functions call hash_secret", &["seal_credential"]),
        ("which functions call fetch_page", &["parse_links", "crawl"]),
        ("how are login sessions persisted", &["save_session"]),
        ("how are access tokens granted", &["grant_token"]),
        ("what seals a credential", &["seal_credential"]),
        ("where are anchor links extracted", &["parse_links"]),
        ("grant_token", &["grant_token"]),
        ("save_session", &["save_session"]),
        ("Sessions persist via save_session", &["save_session"]),
        (
            "Seals a credential with a one-way hash",
            &["seal_credential"],
        ),
    ];
    for (query, goldens) in answerable {
        let top = overlap_top(dir.path(), query);
        let want: Vec<String> = goldens
            .iter()
            .map(|name| overlap_id(dir.path(), name))
            .collect();
        if top
            .as_deref()
            .is_some_and(|top| want.iter().any(|id| id == top))
        {
            score += 1;
        }
    }
    assert!(score >= 15, "near-miss correct-or-silent {score}/20");
}

fn metered_coverage(dir: &std::path::Path, query: &str) -> (usize, usize, usize, usize) {
    let conn = super::index::open_readonly(&dir.join("index.db")).expect("open");
    let verdict = super::intent::classify(query);
    let target = verdict.target.clone();
    let routed = super::route::route(
        &conn,
        &super::vectors::Memtable::default(),
        query,
        None,
        10,
        RecallConfig::Full,
    )
    .expect("route");
    let gated = gated(dir, query);
    let routed_cov =
        super::gate::subject_coverage(&conn, &routed.output.hits, query, target.as_deref())
            .expect("coverage");
    let kept_cov = super::gate::subject_coverage(&conn, &gated.kept, query, target.as_deref())
        .expect("coverage");
    (
        routed_cov.naming,
        routed_cov.examined,
        kept_cov.naming,
        kept_cov.examined,
    )
}

#[test]
fn meter_silence_rows_score_zero() {
    // Eight plausible-but-absent queries: the gate keeps nothing,
    // so nothing names the subject. Shadow-only — reported, never
    // narrowing.
    let dir = tempfile::tempdir().expect("tempdir");
    overlap_db(dir.path());
    for query in [
        "where is nosuchsymbol defined",
        "callers of nosuchfunction",
        "where is beta_gamma defined",
        "callers of alph",
        "what does nosuchfn do",
        "define vaporware",
        "who calls ghostfn",
        "where is quantum_flux defined",
    ] {
        let (_, _, naming, examined) = metered_coverage(dir.path(), query);
        assert_eq!((naming, examined), (0, 0), "{query} names nothing");
    }
}

#[test]
fn meter_resolving_subjects_score_one() {
    // Verbs steering with resolving targets: every kept hit names
    // the asked subject through its symbol or verified edges.
    let dir = tempfile::tempdir().expect("tempdir");
    fixture_db(dir.path());
    for query in ["callers of alpha", "where is beta defined"] {
        let (_, _, naming, examined) = metered_coverage(dir.path(), query);
        assert!(examined > 0, "{query} keeps evidence");
        assert_eq!(naming, examined, "{query} every kept hit names");
    }
}

#[test]
fn meter_clean_golden_rows_score_one() {
    // E7 answerable rows whose kept sets are clean: every kept hit
    // names the subject. Filler frame-word targets fall back to the
    // query terms — frame words are never subjects.
    let dir = tempfile::tempdir().expect("tempdir");
    overlap_db(dir.path());
    for query in [
        "which functions call seal_credential",
        "which functions call save_session",
        "which functions call hash_secret",
        "which functions call fetch_page",
        "how are login sessions persisted",
        "grant_token",
        "save_session",
        "Sessions persist via save_session",
        "Seals a credential with a one-way hash",
    ] {
        let (_, _, naming, examined) = metered_coverage(dir.path(), query);
        assert!(examined > 0, "{query} keeps evidence");
        assert_eq!(naming, examined, "{query} every kept hit names");
    }
}

#[test]
fn meter_flags_prose_junk_on_answerable_rows() {
    // Two answerable rows keep the same prose fragment ("Session
    // notes") that grounds only through incidental vocabulary:
    // what-seals names 4/5, access-tokens 1/2. The meter reports
    // the gap; the gate keeps serving (shadow-only). Pinning the
    // exact counts — a future gate must move these deliberately,
    // never by accident.
    let dir = tempfile::tempdir().expect("tempdir");
    overlap_db(dir.path());
    let (_, _, naming, examined) = metered_coverage(dir.path(), "what seals a credential");
    assert_eq!((naming, examined), (4, 5), "one kept hit names nothing");
    let conn = super::index::open_readonly(&dir.path().join("index.db")).expect("open");
    let gated = gated(dir.path(), "what seals a credential");
    let rows =
        super::gate::grounding_audit(&conn, &gated.kept, "what seals a credential").expect("audit");
    let junk = rows.iter().find(|row| row.stripped == 0).expect("junk row");
    assert!(junk.enriched > 0, "junk grounds enriched-only");
}

#[test]
fn meter_flags_appendage_grounded_junk() {
    // "how are access tokens granted" keeps a prose fragment that
    // grounds only through incidental vocabulary — half the kept
    // set names nothing structurally. The meter reports it; the
    // gate keeps serving (shadow-only).
    let dir = tempfile::tempdir().expect("tempdir");
    overlap_db(dir.path());
    let (_, _, naming, examined) = metered_coverage(dir.path(), "how are access tokens granted");
    assert_eq!((naming, examined), (1, 2), "one kept hit names nothing");
    let conn = super::index::open_readonly(&dir.path().join("index.db")).expect("open");
    let gated = gated(dir.path(), "how are access tokens granted");
    let rows = super::gate::grounding_audit(&conn, &gated.kept, "how are access tokens granted")
        .expect("audit");
    assert_eq!(rows.len(), 2);
    let junk = rows.iter().find(|row| row.stripped == 0).expect("junk row");
    assert!(junk.enriched > 0, "junk grounds enriched-only");
    let golden = rows
        .iter()
        .find(|row| row.stripped > 0)
        .expect("golden row");
    assert!(golden.enriched > 0, "golden grounds both ways");
}

#[test]
fn meter_agrees_with_gate_emptied_miss() {
    // "where are anchor links extracted" is answerable but the gate
    // empties it (a battery miss): the meter scores 0.0 on the empty
    // kept set, agreeing with the abstention instead of inventing one.
    let dir = tempfile::tempdir().expect("tempdir");
    overlap_db(dir.path());
    let (_, _, naming, examined) = metered_coverage(dir.path(), "where are anchor links extracted");
    assert_eq!((naming, examined), (0, 0));
}

#[test]
fn audit_keeps_golden_grounding_intact() {
    // Caller-seeking kept sets: every hit grounds with the
    // appendages stripped — stripping removes no golden's
    // grounding entirely (zero golden loss, the load-bearing bar
    // for any future abstention gate).
    let dir = tempfile::tempdir().expect("tempdir");
    overlap_db(dir.path());
    let conn = super::index::open_readonly(&dir.path().join("index.db")).expect("open");
    for query in [
        "which functions call seal_credential",
        "which functions call save_session",
        "which functions call hash_secret",
        "which functions call fetch_page",
        "how are login sessions persisted",
        "grant_token",
        "save_session",
        "Sessions persist via save_session",
        "Seals a credential with a one-way hash",
    ] {
        let gated = gated(dir.path(), query);
        assert!(!gated.kept.is_empty(), "{query} keeps evidence");
        let rows = super::gate::grounding_audit(&conn, &gated.kept, query).expect("audit");
        assert_eq!(rows.len(), gated.kept.len(), "{query}");
        for row in &rows {
            assert!(row.enriched > 0, "{query} {} grounds enriched", row.id);
            assert!(
                row.stripped > 0,
                "{query} {} keeps stripped grounding",
                row.id
            );
        }
        let again = super::gate::grounding_audit(&conn, &gated.kept, query).expect("audit");
        assert_eq!(rows, again, "{query} attribution is deterministic");
    }
}

#[test]
fn audit_log_reports_stripped_junk() {
    // The audit log: per-hit enriched-vs-stripped counts over the
    // flagged row. Same bytes, same rows — the tripwire below pins
    // the shape, the eprintln carries the table into the gate log.
    let dir = tempfile::tempdir().expect("tempdir");
    overlap_db(dir.path());
    let conn = super::index::open_readonly(&dir.path().join("index.db")).expect("open");
    let query = "how are access tokens granted";
    let gated = gated(dir.path(), query);
    let rows = super::gate::grounding_audit(&conn, &gated.kept, query).expect("audit");
    let mut losing = 0;
    for row in &rows {
        eprintln!(
            "audit {query} {} enriched={} stripped={}",
            row.id.replace('\0', "|"),
            row.enriched,
            row.stripped
        );
        if row.stripped == 0 && row.enriched > 0 {
            losing += 1;
        }
    }
    assert_eq!(losing, 1, "exactly the junk hit loses all grounding");
}

/// Negative-battery grounding audit (supplementary, ignored): the
/// 13 frozen 192 negatives plus the 6 probe controls through a
/// calibration index. Reads `LODESTAR_CALIBRATION_DB` (index.db);
/// skips cleanly when unset, per the live-test skip-not-fail
/// contract. Shadow-only: asserts determinism and logs the
/// enriched-vs-stripped table — never a silence bar (P6 owns the
/// abstention calibration, not this milestone).
#[test]
#[ignore = "needs LODESTAR_CALIBRATION_DB index; skips without it"]
fn negative_battery_grounding_audit() {
    let Some(db) = std::env::var("LODESTAR_CALIBRATION_DB")
        .ok()
        .filter(|path| std::path::Path::new(path).exists())
    else {
        eprintln!("skipping negative-battery audit: LODESTAR_CALIBRATION_DB unset");
        return;
    };
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crate sits two levels under the workspace root")
        .to_path_buf();
    let mut queries: Vec<(String, String)> = Vec::new();
    let dev = std::fs::read_to_string(root.join("bench/goldens/lodestar-dev.jsonl"))
        .expect("dev goldens read");
    for line in dev.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let row: serde_json::Value = serde_json::from_str(line).expect("golden parses");
        if row.get("class").and_then(|class| class.as_str()) == Some("negative") {
            queries.push((
                row.get("id")
                    .and_then(|id| id.as_str())
                    .unwrap_or_default()
                    .to_string(),
                row.get("query")
                    .and_then(|query| query.as_str())
                    .unwrap_or_default()
                    .to_string(),
            ));
        }
    }
    let probe = std::fs::read_to_string(root.join("bench/goldens/probe-36.jsonl"))
        .expect("probe goldens read");
    for line in probe.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let row: serde_json::Value = serde_json::from_str(line).expect("golden parses");
        if row.get("control").and_then(serde_json::Value::as_bool) == Some(true) {
            queries.push((
                row.get("id")
                    .and_then(|id| id.as_str())
                    .unwrap_or_default()
                    .to_string(),
                row.get("query")
                    .and_then(|query| query.as_str())
                    .unwrap_or_default()
                    .to_string(),
            ));
        }
    }
    assert!(!queries.is_empty(), "frozen negative sets load");
    let conn = super::index::open_readonly(std::path::Path::new(&db)).expect("open");
    let staged = super::vectors::Memtable::default();
    let mut served_junk = 0;
    let mut stripped_silent = 0;
    for (id, query) in &queries {
        let verdict = super::intent::classify(query);
        let gate = super::gate::policy_for_surface(
            common_core::string::fts_match_tokens(query).len(),
            super::gate::Surface::Search,
        );
        let gated = super::route::route_gated_with_verdict(
            &conn,
            &staged,
            query,
            verdict.clone(),
            None,
            10,
            RecallConfig::Full,
            &gate,
        )
        .expect("route_gated");
        let coverage =
            super::gate::subject_coverage(&conn, &gated.kept, query, verdict.target.as_deref())
                .expect("coverage");
        let rows = super::gate::grounding_audit(&conn, &gated.kept, query).expect("audit");
        let again = super::gate::grounding_audit(&conn, &gated.kept, query).expect("audit");
        assert_eq!(rows, again, "{id} attribution is deterministic");
        let losing = rows
            .iter()
            .filter(|row| row.stripped == 0 && row.enriched > 0)
            .count();
        if !gated.kept.is_empty() {
            served_junk += 1;
        }
        if coverage.naming == 0 {
            stripped_silent += 1;
        }
        eprintln!(
            "negative-audit {id} kept={} naming={}/{} losing={}",
            gated.kept.len(),
            coverage.naming,
            coverage.examined,
            losing
        );
        for row in &rows {
            if row.stripped == 0 && row.enriched > 0 {
                eprintln!("  junk {} enriched={} stripped=0", row.id, row.enriched);
            }
        }
    }
    eprintln!(
        "negative-audit summary queries={} served-nonenempty={} naming-zero={}",
        queries.len(),
        served_junk,
        stripped_silent
    );
}

fn neg_queries() -> Vec<&'static str> {
    vec![
        "xyzzy-nonexistent-symbol-qqq",
        "xyzzy-action_pill_px-after-qqq",
        "xyzzy-all_properties-answer_prompt_version-qqq",
        "xyzzy-argument_deps-actfn-qqq",
        "xyzzy-adaptererror-adoptioninfo-qqq",
        "xyzzy-anchorsource-annotationheads-qqq",
        "xyzzy-annotationrecord-annotationsource-qqq",
        "xyzzy-annotationvalidator-answerenvelope-qqq",
        "xyzzy-answermode-applytool-qqq",
        "xyzzy-arcreadyconfig-artifactdownloaderror-qqq",
        "xyzzy-artifactfetcherror-artifactsources-qqq",
        "xyzzy-asciialnumtokens-asyncbind-qqq",
        "xyzzy-atomictokenbudget-auditentry-qqq",
    ]
}

fn neg_fixture(root: &std::path::Path) {
    let decoys = [
        ("helper_a", "xyzzy nonexistent symbol qqq"),
        ("helper_b", "xyzzy action_pill_px after qqq"),
        ("helper_c", "xyzzy all_properties answer_prompt_version qqq"),
        ("helper_d", "xyzzy argument_deps actfn qqq"),
        ("helper_e", "xyzzy adaptererror adoptioninfo qqq"),
        ("helper_f", "xyzzy anchorsource annotationheads qqq"),
        ("helper_g", "xyzzy annotationrecord annotationsource qqq"),
        ("helper_h", "xyzzy annotationvalidator answerenvelope qqq"),
        ("helper_i", "xyzzy answermode applytool qqq"),
        ("helper_j", "xyzzy arcreadyconfig artifactdownloaderror qqq"),
        ("helper_k", "xyzzy artifactfetcherror artifactsources qqq"),
        ("helper_l", "xyzzy asciialnumtokens asyncbind qqq"),
        ("helper_m", "xyzzy atomictokenbudget auditentry qqq"),
    ];
    let mut text = String::new();
    for (name, words) in decoys {
        let _ = write!(
            text,
            "fn {name}() -> u64 {{\n    // {words} review\n    1\n}}\n"
        );
    }
    std::fs::write(root.join("decoys.rs"), text).expect("write");
}

fn neg_build(root: &std::path::Path) -> rusqlite::Connection {
    let plugins = super::extract::plugins();
    let text = std::fs::read_to_string(root.join("decoys.rs")).expect("read");
    let table = super::extract::extract_file(&plugins, "decoys.rs", &text)
        .expect("extract")
        .expect("claimed");
    let db = root.join("index.db");
    super::index::build_index(&db, root, &[("decoys.rs".to_string(), table)], &[]).expect("build");
    super::index::open_readonly(&db).expect("open")
}

fn neg_gate(require_naming: bool) -> super::gate::RecallGate {
    super::gate::RecallGate {
        min_matched_terms: 1,
        vector_margin: 1.0,
        fail_open: false,
        require_subject_naming: require_naming,
    }
}

fn neg_served(conn: &rusqlite::Connection, query: &str, require_naming: bool) -> bool {
    let staged = super::vectors::Memtable::default();
    let gated = super::route::route_gated(
        conn,
        &staged,
        query,
        None,
        10,
        RecallConfig::Full,
        &neg_gate(require_naming),
    )
    .expect("route_gated");
    !gated.kept.is_empty()
}

#[test]
fn naming_gate_disabled_serves_decoy_junk() {
    // Baseline shape: with the naming gate off, every frozen
    // negative serves its decoy (0/13 silent). Red-first companion
    // to the enablement pin below — documents what the gate must
    // improve, never a behavior to keep.
    let dir = tempfile::tempdir().expect("tempdir");
    neg_fixture(dir.path());
    let conn = neg_build(dir.path());
    let mut served = 0;
    for query in neg_queries() {
        if neg_served(&conn, query, false) {
            served += 1;
        }
    }
    assert_eq!(served, 13, "all decoys serve with the gate off");
}

#[test]
fn naming_gate_silences_unresolvable_junk() {
    // Enablement pin: with the naming gate on, the decoy kept sets
    // name nothing structural, so a parity-band majority goes
    // silent — same bar as the battery (≥6/13), same frozen set.
    let dir = tempfile::tempdir().expect("tempdir");
    neg_fixture(dir.path());
    let conn = neg_build(dir.path());
    let mut silent = 0;
    for query in neg_queries() {
        if !neg_served(&conn, query, true) {
            silent += 1;
        }
    }
    // Measured 13/13 on the scrubbed fixture (every decoy names
    // nothing); the pin holds the parity band, not the count.
    assert!(silent >= 6, "parity band silences {silent}/13");
}

#[test]
fn naming_gate_keeps_naming_evidence() {
    // Enablement blast-radius pin: with the naming gate on, every
    // E7 answerable kept set still flows (all name something), so
    // enabling cannot flip a golden into an abstention here. The
    // silence rows stay empty either way.
    let dir = tempfile::tempdir().expect("tempdir");
    overlap_db(dir.path());
    let conn = super::index::open_readonly(&dir.path().join("index.db")).expect("open");
    let staged = super::vectors::Memtable::default();
    let queries = [
        "which functions call seal_credential",
        "which functions call save_session",
        "which functions call hash_secret",
        "which functions call fetch_page",
        "how are login sessions persisted",
        "how are access tokens granted",
        "what seals a credential",
        "where are anchor links extracted",
        "grant_token",
        "save_session",
        "Sessions persist via save_session",
        "Seals a credential with a one-way hash",
        "where is nosuchsymbol defined",
        "callers of nosuchfunction",
        "where is beta_gamma defined",
        "callers of alph",
        "what does nosuchfn do",
        "define vaporware",
        "who calls ghostfn",
        "where is quantum_flux defined",
    ];
    for query in queries {
        let verdict = super::intent::classify(query);
        let gate = strict_gate(query);
        let plain = super::route::route_gated_with_verdict(
            &conn,
            &staged,
            query,
            verdict.clone(),
            None,
            10,
            RecallConfig::Full,
            &gate,
        )
        .expect("route_gated");
        let mut named_gate = gate;
        named_gate.require_subject_naming = true;
        let named = super::route::route_gated_with_verdict(
            &conn,
            &staged,
            query,
            verdict,
            None,
            10,
            RecallConfig::Full,
            &named_gate,
        )
        .expect("route_gated");
        assert_eq!(
            named.kept.iter().map(|hit| &hit.id).collect::<Vec<_>>(),
            plain.kept.iter().map(|hit| &hit.id).collect::<Vec<_>>(),
            "{query} flows unchanged with naming on"
        );
    }
}
