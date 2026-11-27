//! Symbol and graph plane contracts: exact lookup, dotted/terminal
//! normalization, callers/callees/dependents/ownership, and honest
//! empty for unknown symbols. Included via `#[path]` forwarders from
//! `read/planes`, per repo convention. Hermetic: hand-built rows in
//! an in-memory index, no endpoint, no parsing.

use super::graph::{CallerFilter, GraphPlane};
use super::symbol::{GuidanceStructureStore, StructureStore, normalize_symbol_query};

fn seed_db() -> crate::query::search_db::GuidanceSearchDb {
    use crate::query::search_db::{FileRecord, FragmentRecord};
    let db = crate::query::search_db::GuidanceSearchDb::open_in_memory().expect("db");
    let file = |id: &str, abs: &str| FileRecord {
        id: id.to_string(),
        absolute_path: abs.to_string(),
        relative_path: abs.trim_start_matches("/repo/").to_string(),
        root_path: "/repo".to_string(),
        size_bytes: 100,
        last_modified_time: 100,
        kind: Some("code".to_string()),
        format: "rust".to_string(),
        content_hash: None,
        index_status: Some("indexed".to_string()),
        fail_count: 0,
        last_error: None,
    };
    let frag = |id: &str, file_id: &str, symbol: &str| FragmentRecord {
        id: id.to_string(),
        group: None,
        file_id: file_id.to_string(),
        range_json: "{\"kind\":\"item\"}".to_string(),
        content_kind: "text".to_string(),
        content_text: Some(format!("fn {symbol}() {{}}")),
        cjk_text: String::new(),
        symbol_type: Some("function".to_string()),
        symbol_name: Some(symbol.to_string()),
        scope: None,
        signature: Some(format!("fn {symbol}()")),
        doc: None,
        modifiers: String::new(),
        heading: None,
        heading_level: None,
        embedding: None,
    };
    db.upsert_fragments(
        &file("file-a", "/repo/src/a.rs"),
        &[
            frag("a-fn", "file-a", "dispatch"),
            frag("a-help", "file-a", "helper"),
        ],
        &[crate::query::search_db::FragmentLemma {
            fragment_id: "a-fn".to_string(),
            lemma: "dispatch".to_string(),
            confidence: 1.0,
        }],
    )
    .expect("seed a");
    db.upsert_fragments(
        &file("file-b", "/repo/src/b.rs"),
        &[
            frag("b-run", "file-b", "runner"),
            frag("b-fn", "file-b", "dispatch"),
        ],
        &[],
    )
    .expect("seed b");
    // Plain symbol rows mirror the harvest (fragments carry the text,
    // `symbols` carries identity): a homonym definition plus unique names.
    // (`replace_symbols` is delete-by-file, so rows batch per file.)
    for (file_id, rows) in [
        (
            "file-a",
            vec![("file-a#dispatch", "dispatch"), ("file-a#helper", "helper")],
        ),
        (
            "file-b",
            vec![("file-b#runner", "runner"), ("file-b#dispatch", "dispatch")],
        ),
    ] {
        db.replace_symbols(
            &rows
                .into_iter()
                .map(|(symbol_id, name)| crate::query::search_db::SymbolRecord {
                    symbol_id: symbol_id.to_string(),
                    file_id: file_id.to_string(),
                    name: Some(name.to_string()),
                    scope: None,
                    interface_hash: format!("hash-{symbol_id}"),
                })
                .collect::<Vec<_>>(),
        )
        .expect("seed symbols");
    }
    // Graph rows declare definitions with their calls: b's runner
    // calls dispatch (defined twice → homonym tier); a's helper calls
    // dispatch in its own file (same-file callers resolve like
    // cross-file ones).
    db.replace_file_graph(
        "/repo/src/b.rs",
        &[],
        &[
            ("runner".to_string(), vec!["dispatch".to_string()]),
            ("dispatch".to_string(), vec![]),
        ],
    )
    .expect("graph b");
    db.replace_file_graph(
        "/repo/src/a.rs",
        &[],
        &[
            ("dispatch".to_string(), vec![]),
            ("helper".to_string(), vec!["dispatch".to_string()]),
        ],
    )
    .expect("graph a");
    db
}

#[test]
fn symbol_query_normalizes_dotted_and_terminal_forms() {
    assert_eq!(
        normalize_symbol_query("dispatch"),
        vec!["dispatch".to_string()]
    );
    assert_eq!(
        normalize_symbol_query("engine.gen_scoped"),
        vec!["engine.gen_scoped".to_string(), "gen_scoped".to_string()]
    );
    assert!(normalize_symbol_query(" ").is_empty(), "expected empty");
    assert_eq!(
        normalize_symbol_query("\"quoted\""),
        vec!["quoted".to_string()]
    );
}

#[test]
fn exact_lookup_lists_homonyms_and_empty_unknowns() {
    let db = seed_db();
    let store = GuidanceStructureStore::new(&db);
    let sites = store.exact_symbols("dispatch");
    assert_eq!(sites.len(), 2, "{sites:?}");
    assert!(sites.iter().any(|site| site.file == "file-a"));
    assert!(sites.iter().any(|site| site.file == "file-b"));
    let runner = store.exact_symbols("runner");
    assert_eq!(runner.len(), 1, "{runner:?}");
    assert_eq!(runner[0].file, "file-b");
    // Dotted forms fall back to the terminal spelling: expansion, not
    // narrowing — tiers on the rows/edges stay authoritative.
    let dotted = store.exact_symbols("a.dispatch");
    assert_eq!(dotted, sites, "{dotted:?}");
    assert!(
        store.exact_symbols("no_such_symbol").is_empty(),
        "expected empty"
    );
    assert!(store.exact_symbols("").is_empty(), "expected empty");
}

#[test]
fn callers_expand_homonyms_with_tiers() {
    use crate::graph_index::ResolutionMethod;
    let db = seed_db();
    let plane = GraphPlane::hydrate(&db, &["/repo".to_string()]).expect("hydrate");
    let callers = plane.callers("dispatch");
    // Cross-file (b's runner) and same-file (a's helper) callers both
    // resolve; the homonym tier counts both definitions.
    assert_eq!(callers.len(), 2, "{callers:?}");
    assert!(
        callers
            .iter()
            .any(|caller| caller.file == "/repo/src/b.rs"
                && caller.symbol.as_deref() == Some("runner")),
        "{callers:?}"
    );
    assert!(
        callers
            .iter()
            .any(|caller| caller.file == "/repo/src/a.rs"
                && caller.symbol.as_deref() == Some("helper")),
        "{callers:?}"
    );
    assert!(
        callers
            .iter()
            .all(|caller| caller.resolution == ResolutionMethod::Homonym { count: 2 }),
        "{callers:?}"
    );
    // Terminal form reaches the same edge as the dotted form.
    let dotted = plane.callers("engine.dispatch");
    assert_eq!(dotted, callers);
    // Unknown symbols are honest empty, never lexical junk.
    assert!(plane.callers("no_such_symbol").is_empty(), "expected empty");
    assert!(plane.callers("").is_empty(), "expected empty");
}

fn two_crate_db() -> crate::query::search_db::GuidanceSearchDb {
    // One homonym split across two crates: alpha defines and calls
    // `duet`, beta defines and calls `duet`.
    use crate::query::search_db::{FileRecord, FragmentRecord};
    let db = crate::query::search_db::GuidanceSearchDb::open_in_memory().expect("db");
    let file = |id: &str, abs: &str| FileRecord {
        id: id.to_string(),
        absolute_path: abs.to_string(),
        relative_path: abs.trim_start_matches("/repo/").to_string(),
        root_path: "/repo".to_string(),
        size_bytes: 100,
        last_modified_time: 100,
        kind: Some("code".to_string()),
        format: "rust".to_string(),
        content_hash: None,
        index_status: Some("indexed".to_string()),
        fail_count: 0,
        last_error: None,
    };
    let frag = |id: &str, file_id: &str, symbol: &str| FragmentRecord {
        id: id.to_string(),
        group: None,
        file_id: file_id.to_string(),
        range_json: "{\"kind\":\"item\"}".to_string(),
        content_kind: "text".to_string(),
        content_text: Some(format!("fn {symbol}() {{}}")),
        cjk_text: String::new(),
        symbol_type: Some("function".to_string()),
        symbol_name: Some(symbol.to_string()),
        scope: None,
        signature: None,
        doc: None,
        modifiers: String::new(),
        heading: None,
        heading_level: None,
        embedding: None,
    };
    db.upsert_fragments(
        &file("a", "/repo/src/alpha/a.rs"),
        &[
            frag("a-duet", "a", "duet"),
            frag("a-sing", "a", "sing_alpha"),
        ],
        &[],
    )
    .expect("seed a");
    db.upsert_fragments(
        &file("b", "/repo/src/beta/b.rs"),
        &[
            frag("b-duet", "b", "duet"),
            frag("b-sing", "b", "sing_beta"),
        ],
        &[],
    )
    .expect("seed b");
    db.replace_file_graph(
        "/repo/src/alpha/a.rs",
        &[],
        &[
            ("duet".to_string(), vec![]),
            ("sing_alpha".to_string(), vec!["duet".to_string()]),
        ],
    )
    .expect("graph a");
    db.replace_file_graph(
        "/repo/src/beta/b.rs",
        &[],
        &[
            ("duet".to_string(), vec![]),
            ("sing_beta".to_string(), vec!["duet".to_string()]),
        ],
    )
    .expect("graph b");
    db
}

#[test]
fn scoped_planes_narrow_homonyms_to_the_named_crate() {
    let db = two_crate_db();
    let plane = GraphPlane::hydrate(&db, &["/repo".to_string()]).expect("hydrate");
    assert_eq!(plane.callers("duet").len(), 2, "unscoped spans both crates");
    let alpha = vec!["src/alpha".to_string()];
    let callers = plane.callers_in_scope("duet", CallerFilter::default(), &alpha);
    assert_eq!(callers.len(), 1, "{callers:?}");
    assert_eq!(callers[0].file, "/repo/src/alpha/a.rs");
    assert_eq!(callers[0].symbol.as_deref(), Some("sing_alpha"));
    let callees = plane.callees_in_scope("sing_alpha", &alpha);
    assert_eq!(callees.len(), 1, "{callees:?}");
    assert_eq!(callees[0].name, "duet");
    let dependents = plane.dependents_in_scope("sing_alpha", &alpha);
    assert!(
        dependents.contains(&"/repo/src/alpha/a.rs".to_string()),
        "scope-owned seed always present: {dependents:?}"
    );
    // A scope naming no definition reads as empty: the engine falls
    // back to the unscoped planes, never to nothing.
    let nowhere = vec!["src/nope".to_string()];
    assert!(
        plane
            .callers_in_scope("duet", CallerFilter::default(), &nowhere)
            .is_empty(),
        "expected empty"
    );
    assert!(
        plane.callees_in_scope("duet", &nowhere).is_empty(),
        "expected empty"
    );
    assert!(
        plane.dependents_in_scope("duet", &nowhere).is_empty(),
        "expected empty"
    );
}

#[test]
fn callees_come_from_definition_sites() {
    let db = seed_db();
    let plane = GraphPlane::hydrate(&db, &["/repo".to_string()]).expect("hydrate");
    let callees = plane.callees("runner");
    assert_eq!(callees.len(), 1, "{callees:?}");
    assert_eq!(callees[0].name, "dispatch");
    assert_eq!(callees[0].file, "/repo/src/b.rs");
    let helper_callees = plane.callees("helper");
    assert_eq!(
        helper_callees
            .iter()
            .map(|callee| callee.name.as_str())
            .collect::<Vec<_>>(),
        vec!["dispatch"],
        "same-file calls list at their definition site: {helper_callees:?}"
    );
    assert!(plane.callees("no_such_symbol").is_empty(), "expected empty");
}

#[test]
fn dependents_cover_callers_and_definitions() {
    let db = seed_db();
    let plane = GraphPlane::hydrate(&db, &["/repo".to_string()]).expect("hydrate");
    let dependents = plane.dependents("dispatch");
    assert!(
        dependents.contains(&"/repo/src/a.rs".to_string()),
        "{dependents:?}"
    );
    assert!(
        dependents.contains(&"/repo/src/b.rs".to_string()),
        "{dependents:?}"
    );
    assert!(
        plane.dependents("no_such_symbol").is_empty(),
        "expected empty"
    );
}

#[test]
fn owner_comes_from_the_component_gate() {
    let db = seed_db();
    let plane = GraphPlane::hydrate(&db, &["/repo".to_string()]).expect("hydrate");
    let owner = plane.owner("src/guidance/src/read/planes/graph.rs");
    assert_eq!(owner.package, "guidance-core", "{owner:?}");
    assert_eq!(plane.owner("src/unknown-thing/x.rs").package, "unknown");
}

#[test]
fn caller_findings_carry_edge_tiers() {
    // Every finding that names an edge renders its tier through
    // the shared `as_str` contract, alongside the ambiguity note.
    use super::graph::CallSite;
    use crate::graph_index::{EdgeTier, ResolutionMethod};
    let unique = CallSite {
        file: "a.rs".to_string(),
        symbol: Some("f".to_string()),
        resolution: ResolutionMethod::Unique,
        tier: EdgeTier::Syntactic,
    };
    assert_eq!(unique.tier_note(), " (syntactic)");
    let homonym = CallSite {
        file: "b.rs".to_string(),
        symbol: None,
        resolution: ResolutionMethod::Homonym { count: 2 },
        tier: EdgeTier::Syntactic,
    };
    assert_eq!(homonym.tier_note(), " (syntactic, ambiguous: 2 candidates)");
    let resolved = CallSite {
        file: "c.rs".to_string(),
        symbol: Some("g".to_string()),
        resolution: ResolutionMethod::Unique,
        tier: EdgeTier::Resolved,
    };
    assert_eq!(resolved.tier_note(), " (resolved)");
}

#[test]
fn resolved_import_edges_join_dependents() {
    // Resolved imports join dependents: a `crate::` edge that
    // resolves at hydration pulls its importer into dependents.
    use crate::query::search_db::{FileRecord, FragmentRecord};
    let db = crate::query::search_db::GuidanceSearchDb::open_in_memory().expect("db");
    let file = |id: &str, abs: &str| FileRecord {
        id: id.to_string(),
        absolute_path: abs.to_string(),
        relative_path: abs.trim_start_matches("/repo/").to_string(),
        root_path: "/repo".to_string(),
        size_bytes: 100,
        last_modified_time: 100,
        kind: Some("code".to_string()),
        format: "rust".to_string(),
        content_hash: None,
        index_status: Some("indexed".to_string()),
        fail_count: 0,
        last_error: None,
    };
    let frag = |id: &str, file_id: &str, symbol: &str| FragmentRecord {
        id: id.to_string(),
        group: None,
        file_id: file_id.to_string(),
        range_json: "{\"kind\":\"item\"}".to_string(),
        content_kind: "code".to_string(),
        content_text: Some(format!("pub struct {symbol};")),
        cjk_text: String::new(),
        symbol_type: Some("struct".to_string()),
        symbol_name: Some(symbol.to_string()),
        scope: None,
        signature: None,
        doc: None,
        modifiers: String::new(),
        heading: None,
        heading_level: None,
        embedding: None,
    };
    for (id, abs, sym) in [
        ("file-lib", "/repo/src/pkg/src/lib.rs", "lib"),
        ("file-a", "/repo/src/pkg/src/a.rs", "Thing"),
        ("file-b", "/repo/src/pkg/src/sub/b.rs", "b"),
    ] {
        db.upsert_fragments(&file(id, abs), &[frag(&format!("{id}-frag"), id, sym)], &[])
            .expect("seed file");
    }
    db.replace_file_graph(
        "/repo/src/pkg/src/lib.rs",
        &[],
        &[("lib".to_string(), vec![])],
    )
    .expect("graph lib");
    db.replace_file_graph(
        "/repo/src/pkg/src/a.rs",
        &[],
        &[("Thing".to_string(), vec![])],
    )
    .expect("graph a");
    db.replace_file_graph(
        "/repo/src/pkg/src/sub/b.rs",
        &["crate::a::Thing".to_string()],
        &[("b".to_string(), vec!["Thing".to_string()])],
    )
    .expect("graph b");
    let plane = GraphPlane::hydrate(&db, &["/repo".to_string()]).expect("hydrate");
    let dependents = plane.dependents("Thing");
    assert!(
        dependents.contains(&"/repo/src/pkg/src/sub/b.rs".to_string()),
        "resolved importer joins dependents: {dependents:?}"
    );
    for site in plane.callers("Thing") {
        assert_eq!(site.tier, crate::graph_index::EdgeTier::Syntactic);
    }
}
