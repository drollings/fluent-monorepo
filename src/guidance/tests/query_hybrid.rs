use super::*;
use crate::query::db_storage::GuidanceDbStorage;
use crate::query::ingest::ingest_text_file;
use crate::query::recall::run_recall;
use crate::query::strategy::QueryIntent;
use crate::search_types::FileInfo;

// Search-only slice of `cli.test.mjs:602`: an indexed workspace answers a
// symbol query with the right file. Full CLI parity arrives in P5.

fn file_info(id: &str, relative: &str) -> FileInfo {
    FileInfo {
        id: id.to_string(),
        absolute_path: format!("/repo/{relative}"),
        relative_path: relative.to_string(),
        root_path: "/repo".to_string(),
        size_bytes: 64,
        last_modified_time: 100,
        content_hash: None,
        kind: Some(crate::search_types::FileKind::Code),
        format: "typescript".to_string(),
        index_status: None,
    }
}

fn seed_workflow_repo(db: &crate::query::search_db::GuidanceSearchDb) {
    ingest_text_file(
        db,
        &file_info("example", "src/example.ts"),
        "export const FirstWorkflowSymbol = 41;\n",
        None,
        None,
    )
    .expect("ingest example");
    ingest_text_file(
        db,
        &file_info("other", "src/other.ts"),
        "export const UnrelatedHelper = 7;\n",
        None,
        None,
    )
    .expect("ingest other");
}

#[test]
fn indexed_workspace_answers_symbol_search() {
    let db = crate::query::search_db::GuidanceSearchDb::open_in_memory().expect("db");
    seed_workflow_repo(&db);
    let storage = GuidanceDbStorage::new(&db);
    let engine = crate::query_engine::QueryEngine::new();
    let stages = engine
        .hybrid_explain("FirstWorkflowSymbol", &storage, None, None, 5)
        .expect("hybrid");
    assert!(!stages.is_empty(), "expected non-empty");
    assert!(stages.iter().any(|stage| stage.source == "src/example.ts"));
    // Trace provenance rides on every hybrid stage.
    assert!(stages.iter().all(|stage| stage.trace.is_some()));
    // A nonsense query finds nothing.
    let result = engine.hybrid_explain("zzz-no-such-symbol", &storage, None, None, 5);
    assert!(matches!(
        result,
        Err(crate::query_engine::QueryEngineError::NoResults)
    ));
}

#[test]
fn uncitable_code_hits_never_reach_render() {
    use crate::query::hybrid::stages_from_hits;
    use crate::search_types::{
        Entity, FileInfo, FragmentContent, FragmentSpan, SearchHit, SearchMatchedBy,
    };
    let hit = SearchHit {
        entity: Entity {
            id: "e".to_string(),
            file_id: "f".to_string(),
            range: FragmentSpan::File,
            content: FragmentContent::Text {
                text: "x".to_string(),
            },
            metadata: Some(crate::search_types::EntityMetadata::Code {
                symbol_type: crate::search_types::CodeSymbolType::Function,
                symbol_name: Some("f".to_string()),
                scope: None,
                node_type: None,
                signature: Some("fn f()".to_string()),
                doc: None,
                modifiers: vec![],
            }),
        },
        file: FileInfo {
            id: "f".to_string(),
            ..Default::default()
        },
        evidence: vec![],
        rank: 1,
        score: crate::search_types::RrfScore::new(1.0),
        matched_by: SearchMatchedBy::Fts,
        trace: None,
    };
    // File range → no line → Code stage dropped (G-1.ground).
    assert!(
        stages_from_hits(std::slice::from_ref(&hit)).is_empty(),
        "expected empty"
    );
}

#[test]
fn plan_from_query_marks_identifier_intent_for_symbols() {
    use crate::query::planner::QueryPlanner;
    let planned = QueryPlanner::plan("AlphaSymbol", false);
    assert_eq!(planned.intent, QueryIntent::SingleIdentifier);
    let plan = plan_from_query("AlphaSymbol", &planned, 7);
    // Single-route plan: only conceptual intent earns the Vector
    // route, so rung 3 exists exactly where it may fire.
    assert_eq!(plan.routes.len(), 1);
    assert_eq!(plan.prefer_symbol, Some(true));
    let planned = QueryPlanner::plan("PRIOR_BOOST swamps RRF error message", false);
    assert_eq!(planned.intent, QueryIntent::Conceptual);
    let plan = plan_from_query("PRIOR_BOOST swamps RRF error message", &planned, 7);
    assert_eq!(plan.routes.len(), 2);
    let planned = QueryPlanner::plan("how do things work", false);
    let plan = plan_from_query("how do things work", &planned, 7);
    assert_eq!(plan.prefer_symbol, Some(false));
}

#[test]
fn translator_preserves_planner_verdict() {
    // Every caller passes the verdict it already computed: the
    // translator carries the verdict into the plan, byte-identical
    // for the same verdict.
    use crate::query::planner::QueryPlanner;
    for (query, flag) in [
        ("fuse_candidates", false),
        ("fuse_candidates", true),
        ("how does recall gate decide", false),
        ("how does recall gate decide", true),
        ("callers of fuse_candidates", false),
    ] {
        let planned = QueryPlanner::plan(query, flag);
        let plan = plan_from_query(query, &planned, 10);
        assert_eq!(plan.prefer_symbol, Some(planned.prefer_symbol), "{query:?}");
    }
}

#[test]
fn stages_carry_provenance_vocabulary() {
    use crate::query::planner::QueryPlanner;
    let db = crate::query::search_db::GuidanceSearchDb::open_in_memory().expect("db");
    seed_workflow_repo(&db);
    let storage = GuidanceDbStorage::new(&db);
    let planned = QueryPlanner::plan("FirstWorkflowSymbol", false);
    let plan = plan_from_query("FirstWorkflowSymbol", &planned, 5);
    let output = run_recall(&plan, &storage, None, None).expect("recall");
    assert!(!output.hits.is_empty(), "expected non-empty");
    let stages = stages_from_hits(&output.hits);
    let trace = stages[0].trace.as_ref().expect("trace");
    assert_eq!(trace.matched_by, "fts");
    assert_eq!(trace.rank, 1);
    assert!(!trace.recall.is_empty(), "expected non-empty");
    assert!(
        output
            .timings
            .iter()
            .any(|entry| entry.name == "search_total")
    );
}

#[test]
fn graph_intent_with_one_shaped_symbol_adds_graph_route() {
    // H-53: "callers of X" plans carry a graph route querying the
    // bare symbol; non-Graph intent earns no graph route.
    use crate::query::hybrid::plan_from_query;
    use crate::query::planner::QueryPlanner;
    use crate::search_types::SearchPlanRouteMode;
    let planned = QueryPlanner::plan("callers of fuse_candidates", false);
    let plan = plan_from_query("callers of fuse_candidates", &planned, 10);
    let graph: Vec<&crate::search_types::SearchPlanRoute> = plan
        .routes
        .iter()
        .filter(|route| route.mode == SearchPlanRouteMode::Graph)
        .collect();
    assert_eq!(graph.len(), 1, "one graph route: {:?}", plan.routes);
    assert_eq!(graph[0].query, "fuse_candidates");
    let unshaped = crate::query::planner::PlannedQuery {
        intent: QueryIntent::GeneralSearch,
        prefer_symbol: false,
    };
    let plain = plan_from_query("callers of fuse_candidates", &unshaped, 10);
    assert!(
        plain
            .routes
            .iter()
            .all(|route| route.mode != SearchPlanRouteMode::Graph),
        "no graph route without Graph intent"
    );
}

#[test]
fn graph_intent_does_not_earn_symbol_preference() {
    // Caller-seeking and definition-seeking pull opposite
    // directions; the symbol route would promote the definition
    // over the caller (H-52 post-mortem).
    use crate::query::hybrid::plan_from_query;
    use crate::query::planner::PlannedQuery;
    let graph_verdict = PlannedQuery {
        intent: QueryIntent::Graph,
        prefer_symbol: false,
    };
    let plan = plan_from_query("callers of fuse_candidates", &graph_verdict, 10);
    assert_eq!(plan.prefer_symbol, Some(false));
    let single_verdict = PlannedQuery {
        intent: QueryIntent::SingleIdentifier,
        prefer_symbol: true,
    };
    let single = plan_from_query("fuse_candidates", &single_verdict, 10);
    assert_eq!(single.prefer_symbol, Some(true));
}
