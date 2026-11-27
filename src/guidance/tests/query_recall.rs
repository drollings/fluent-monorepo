use super::*;
use crate::search_types::{
    CodeSymbolType, Entity, EntityFragment, FileInfo, FragmentContent, FragmentSpan, RecallPath,
    SearchPlan, SearchPlanRoute, SearchPlanRouteMode, StorageFilter, StorageHit,
};
use std::sync::Mutex;

// Verbatim ports of `test/unit/search.test.mjs` against a fixture-faithful
// fake storage (`createFixture` role): `:160` validation, `:215` hybrid,
// `:262` short-circuit, `:302` ordered globs.

#[derive(Debug, Clone)]
struct FixtureEntity {
    id: &'static str,
    file_id: &'static str,
    symbol: &'static str,
}

#[derive(Debug, Clone)]
struct FixtureFile {
    id: &'static str,
    relative: &'static str,
    mtime: i64,
}

const FILES: [FixtureFile; 3] = [
    FixtureFile {
        id: "file-a",
        relative: "src/a.ts",
        mtime: 100,
    },
    FixtureFile {
        id: "file-b",
        relative: "src/b.test.ts",
        mtime: 200,
    },
    FixtureFile {
        id: "file-c",
        relative: "docs/c.ts",
        mtime: 300,
    },
];

const ENTITIES: [FixtureEntity; 3] = [
    FixtureEntity {
        id: "entity-a",
        file_id: "file-a",
        symbol: "AlphaSymbol",
    },
    FixtureEntity {
        id: "entity-b",
        file_id: "file-b",
        symbol: "BetaSymbol",
    },
    FixtureEntity {
        id: "entity-c",
        file_id: "file-c",
        symbol: "GammaSymbol",
    },
];

fn fixture_file(file: &FixtureFile) -> FileInfo {
    FileInfo {
        id: file.id.to_string(),
        absolute_path: format!("/repo/{}", file.relative),
        relative_path: file.relative.to_string(),
        root_path: "/repo".to_string(),
        size_bytes: 10,
        last_modified_time: file.mtime,
        content_hash: None,
        kind: Some(crate::search_types::FileKind::Code),
        format: "typescript".to_string(),
        index_status: None,
    }
}

fn fixture_entity(entity: &FixtureEntity) -> Entity {
    Entity {
        id: entity.id.to_string(),
        file_id: entity.file_id.to_string(),
        range: FragmentSpan::Text {
            start_line: 1,
            end_line: 3,
            start_offset: 0,
            end_offset: 30,
        },
        content: FragmentContent::Text {
            text: format!("export function {}() {{}}", entity.symbol),
        },
        metadata: Some(crate::search_types::EntityMetadata::Code {
            symbol_type: CodeSymbolType::Function,
            symbol_name: Some(entity.symbol.to_string()),
            scope: None,
            node_type: Some("function_declaration".to_string()),
            signature: Some(format!("function {}()", entity.symbol)),
            doc: None,
            modifiers: vec![crate::search_types::CodeEntityModifier::Exported],
        }),
    }
}

fn fixture_fragment(entity: &FixtureEntity, path: RecallPath) -> EntityFragment {
    let (id, group) = if entity.id == "entity-a" && path == RecallPath::Vector {
        ("entity-a-fragment", Some("entity-a"))
    } else {
        (entity.id, None)
    };
    EntityFragment {
        id: id.to_string(),
        group: group.map(str::to_string),
        file_id: entity.file_id.to_string(),
        range: FragmentSpan::Text {
            start_line: 1,
            end_line: 3,
            start_offset: 0,
            end_offset: 30,
        },
        content: FragmentContent::Text {
            text: format!("export function {}() {{}}", entity.symbol),
        },
        metadata: Some(crate::search_types::EntityMetadata::Code {
            symbol_type: CodeSymbolType::Function,
            symbol_name: Some(entity.symbol.to_string()),
            scope: None,
            node_type: Some("function_declaration".to_string()),
            signature: Some(format!("function {}()", entity.symbol)),
            doc: None,
            modifiers: vec![crate::search_types::CodeEntityModifier::Exported],
        }),
    }
}

#[derive(Debug, Default)]
struct Calls {
    fts: Vec<(String, usize, StorageFilter)>,
    vector: Vec<(usize, StorageFilter)>,
}

struct FakeStorage {
    calls: Mutex<Calls>,
}

impl FakeStorage {
    fn new() -> Self {
        Self {
            calls: Mutex::new(Calls::default()),
        }
    }

    fn hits(path: RecallPath, filter: &StorageFilter) -> Vec<StorageHit> {
        let mut out = Vec::new();
        let mut entities: Vec<&FixtureEntity> = ENTITIES.iter().collect();
        if path == RecallPath::Vector {
            entities.reverse();
        }
        for (index, entity) in entities.iter().enumerate() {
            if let Some(ids) = &filter.file_ids {
                if !ids.contains(&entity.file_id.to_string()) {
                    continue;
                }
            }
            if !filter.group_ids.is_empty() && !filter.group_ids.contains(&entity.id.to_string()) {
                continue;
            }
            if !filter.symbol_names.is_empty()
                && !filter.symbol_names.contains(&entity.symbol.to_string())
            {
                continue;
            }
            if !filter.symbol_types.is_empty()
                && !filter.symbol_types.contains(&CodeSymbolType::Function)
            {
                continue;
            }
            let file = FILES.iter().find(|f| f.id == entity.file_id).expect("file");
            out.push(StorageHit {
                fragment: fixture_fragment(entity, path),
                file: fixture_file(file),
                rank: index + 1,
                score: 1.0 - index as f64 * 0.1,
            });
        }
        out
    }
}

impl RecallStorage for FakeStorage {
    fn list_files(&self) -> Result<Vec<FileInfo>, RecallError> {
        Ok(FILES.iter().map(fixture_file).collect())
    }

    fn search_fts(
        &self,
        query: &str,
        limit: usize,
        filter: &StorageFilter,
    ) -> Result<Vec<StorageHit>, RecallError> {
        self.calls
            .lock()
            .expect("calls")
            .fts
            .push((query.to_string(), limit, filter.clone()));
        Ok(Self::hits(RecallPath::Fts, filter)
            .into_iter()
            .take(limit)
            .collect())
    }

    fn search_vector(
        &self,
        _embedding: &[f32],
        limit: usize,
        filter: &StorageFilter,
    ) -> Result<Vec<StorageHit>, RecallError> {
        self.calls
            .lock()
            .expect("calls")
            .vector
            .push((limit, filter.clone()));
        Ok(Self::hits(RecallPath::Vector, filter)
            .into_iter()
            .take(limit)
            .collect())
    }

    fn search_lemmas(
        &self,
        lemmas: &[String],
        limit: usize,
        filter: &StorageFilter,
    ) -> Result<Vec<StorageHit>, RecallError> {
        let mut out = Vec::new();
        for entity in &ENTITIES {
            if let Some(ids) = &filter.file_ids {
                if !ids.contains(&entity.file_id.to_string()) {
                    continue;
                }
            }
            if lemmas
                .iter()
                .any(|lemma| entity.symbol.to_lowercase().contains(&lemma.to_lowercase()))
            {
                let file = FILES.iter().find(|f| f.id == entity.file_id).expect("file");
                out.push(StorageHit {
                    fragment: fixture_fragment(entity, RecallPath::Fts),
                    file: fixture_file(file),
                    rank: out.len() + 1,
                    score: 1.0,
                });
            }
            if out.len() >= limit {
                break;
            }
        }
        Ok(out)
    }

    fn get_entity(&self, entity_id: &str) -> Result<Option<(Entity, FileInfo)>, RecallError> {
        let Some(entity) = ENTITIES.iter().find(|e| e.id == entity_id) else {
            return Ok(None);
        };
        let file = FILES.iter().find(|f| f.id == entity.file_id).expect("file");
        Ok(Some((fixture_entity(entity), fixture_file(file))))
    }

    fn list_entities_by_file(&self, file_id: &str) -> Result<Vec<(Entity, FileInfo)>, RecallError> {
        let mut out = Vec::new();
        for entity in ENTITIES.iter().filter(|e| e.file_id == file_id) {
            let file = FILES.iter().find(|f| f.id == entity.file_id).expect("file");
            out.push((fixture_entity(entity), fixture_file(file)));
        }
        Ok(out)
    }
}

struct FakeEmbedder;

impl fluent_llm::embeddings::EmbeddingProvider for FakeEmbedder {
    fn name(&self) -> &'static str {
        "fake"
    }

    fn dimensions(&self) -> u32 {
        2
    }

    fn embed(&self, _text: &str) -> Result<Vec<f32>, fluent_llm::embeddings::EmbeddingError> {
        Ok(vec![1.0, 0.0])
    }

    fn embed_batch(
        &self,
        texts: &[&str],
    ) -> Result<fluent_llm::embeddings::BatchEmbedding, fluent_llm::embeddings::EmbeddingError>
    {
        Ok(fluent_llm::embeddings::BatchEmbedding {
            flat: texts.iter().flat_map(|_| [1.0, 0.0]).collect(),
            count: texts.len(),
            dims: 2,
        })
    }
}

fn route(mode: SearchPlanRouteMode, query: &str) -> SearchPlanRoute {
    SearchPlanRoute {
        mode,
        query: query.to_string(),
    }
}

// --- :160 validation ---

#[test]
fn plan_rejects_empty_routes() {
    let storage = FakeStorage::new();
    let plan = SearchPlan {
        routes: vec![],
        ..Default::default()
    };
    let err = run_recall(&plan, &storage, None, None).unwrap_err();
    assert!(matches!(err, RecallError::EmptyRoutes));
    assert_eq!(err.code(), Some(codes::EMPTY_ROUTES));
}

#[test]
fn plan_rejects_blank_queries_and_bad_time_ranges() {
    let storage = FakeStorage::new();
    let plan = SearchPlan {
        routes: vec![route(SearchPlanRouteMode::Fts, "   ")],
        ..Default::default()
    };
    let err = run_recall(&plan, &storage, None, None).unwrap_err();
    assert!(matches!(err, RecallError::EmptyRouteQuery { .. }));
    assert_eq!(err.code(), Some(codes::EMPTY_ROUTE_QUERY));

    // Unsupported modes are rejected by the closed enum at parse time.
    let bad: Result<SearchPlanRouteMode, _> = serde_json::from_str("\"unsupported\"");
    assert!(bad.is_err());

    // Non-array filters are rejected by the type system (Vec<String>).
    // Negative timestamps and inverted ranges still validate at runtime.
    let plan = SearchPlan {
        routes: vec![route(SearchPlanRouteMode::Fts, "value")],
        modified_after: Some(-1),
        ..Default::default()
    };
    assert!(matches!(
        run_recall(&plan, &storage, None, None).unwrap_err(),
        RecallError::NegativeModifiedTime { .. }
    ));
    let plan = SearchPlan {
        routes: vec![route(SearchPlanRouteMode::Fts, "value")],
        modified_after: Some(20),
        modified_before: Some(10),
        ..Default::default()
    };
    let err = run_recall(&plan, &storage, None, None).unwrap_err();
    assert!(matches!(err, RecallError::InvalidModifiedTimeRange));
    assert_eq!(err.code(), Some(codes::INVALID_MODIFIED_TIME_RANGE));
}

// --- :215 verbatim hybrid ---

#[test]
fn hybrid_search_filters_dedupes_fuses_traces_prefers_symbols_and_tracks() {
    let storage = FakeStorage::new();
    let plan = SearchPlan {
        routes: vec![
            route(SearchPlanRouteMode::Fts, "find Namespace::AlphaSymbol"),
            route(SearchPlanRouteMode::Fts, "secondary"),
            route(SearchPlanRouteMode::Vector, "semantic alpha"),
            route(SearchPlanRouteMode::Vector, "semantic beta"),
        ],
        globs: Some(vec!["src/**".to_string(), "!**/*.test.ts".to_string()]),
        file_types: Some(vec!["ts".to_string()]),
        modified_after: Some(50),
        modified_before: Some(250),
        symbol_types: Some(vec![CodeSymbolType::Function]),
        prefer_symbol: Some(true),
        trace: true,
        limit: Some(1),
        track_entity_id: Some("entity-c".to_string()),
        ..Default::default()
    };
    let output = run_recall(&plan, &storage, Some(&FakeEmbedder), None).expect("recall");
    assert_eq!(
        output
            .plan
            .routes
            .iter()
            .map(|r| r.id.as_str())
            .collect::<Vec<_>>(),
        vec!["fts", "fts-2", "vector", "vector-2"]
    );
    assert_eq!(output.hits[0].entity.id, "entity-a");
    // Ladder serves the precise rung alone: no cross-route fusion,
    // so the hit is FTS-only and the vector rung never runs
    // (rung-skip holds on grounded queries).
    assert_eq!(
        output.hits[0].matched_by,
        crate::search_types::SearchMatchedBy::Fts
    );
    assert!(output.hits[0].evidence.len() >= 2);
    let trace = output.hits[0].trace.as_ref().expect("trace");
    assert!(trace.final_trace.returned_by_limit);
    let tracked = output.tracked_hit.as_ref().expect("tracked");
    assert_eq!(tracked.entity.id, "entity-c");
    let tracked_trace = tracked.trace.as_ref().expect("tracked trace");
    assert!(!tracked_trace.final_trace.returned_by_limit);
    assert!(tracked_trace.recall.iter().all(|recall| {
        recall.reason.as_deref() == Some("Target entity file was excluded by the path filters")
    }));
    let calls = storage.calls.lock().expect("calls");
    assert!(calls.fts.iter().any(|(_, _, filter)| {
        filter
            .symbol_names
            .contains(&"Namespace::AlphaSymbol".to_string())
    }));
    // Rung-skip: precise rung grounds, vector rung never runs.
    assert!(calls.vector.is_empty());
    assert!(
        output
            .timings
            .iter()
            .any(|entry| entry.name == "search_total")
    );
}

// --- :262 short-circuit ---

#[test]
fn short_circuits_empty_path_filters_with_no_file_reasons() {
    let storage = FakeStorage::new();
    let plan = SearchPlan {
        routes: vec![
            route(SearchPlanRouteMode::Fts, "nothing"),
            route(SearchPlanRouteMode::Vector, "nothing"),
        ],
        include_paths: Some(vec!["missing/**".to_string()]),
        track_entity_id: Some("entity-a".to_string()),
        trace: true,
        ..Default::default()
    };
    let output = run_recall(&plan, &storage, Some(&FakeEmbedder), None).expect("recall");
    let calls = storage.calls.lock().expect("calls");
    assert!(calls.fts.is_empty(), "expected empty");
    assert!(calls.vector.is_empty(), "expected empty");
    assert_eq!(output.hits.len(), 1);
    let trace = output.hits[0].trace.as_ref().expect("trace");
    assert!(
        trace.recall.iter().all(|recall| {
            recall.reason.as_deref() == Some("No files matched the path filters")
        })
    );
}

// --- :302 ordered globs ---

#[test]
fn ordered_globs_match_nested_basenames_with_overrides() {
    let storage = FakeStorage::new();
    let plan = SearchPlan {
        routes: vec![route(SearchPlanRouteMode::Fts, "symbol")],
        globs: Some(vec!["!*.ts".to_string(), "a.ts".to_string()]),
        ..Default::default()
    };
    let output = run_recall(&plan, &storage, None, None).expect("recall");
    // Only file-a survives; its entity-a hit carries the file.
    let paths: Vec<&str> = output
        .hits
        .iter()
        .map(|hit| hit.file.relative_path.as_str())
        .collect();
    assert_eq!(paths, vec!["src/a.ts"]);
}

// --- service:747 fused groups equivalent ---

#[test]
fn independent_routes_fuse_into_one_ranked_list() {
    let storage = FakeStorage::new();
    // Two routes, limit 2: both entities surface in one fused list.
    let plan = SearchPlan {
        routes: vec![
            route(SearchPlanRouteMode::Fts, "AlphaSymbol"),
            route(SearchPlanRouteMode::Fts, "BetaSymbol"),
        ],
        limit: Some(2),
        ..Default::default()
    };
    let output = run_recall(&plan, &storage, None, None).expect("recall");
    let ids: Vec<&str> = output
        .hits
        .iter()
        .map(|hit| hit.entity.id.as_str())
        .collect();
    assert_eq!(ids.len(), 2);
    // entity-a scores 1/61+1/61 (rank 1 in both fake routes... both routes
    // return all three in order) — fused order follows summed ranks.
    assert!(ids.contains(&"entity-a"));
    // Limit 1 keeps the head only.
    let plan = SearchPlan {
        routes: vec![
            route(SearchPlanRouteMode::Fts, "AlphaSymbol"),
            route(SearchPlanRouteMode::Fts, "BetaSymbol"),
        ],
        limit: Some(1),
        ..Default::default()
    };
    let output = run_recall(&plan, &storage, None, None).expect("recall");
    assert_eq!(output.hits.len(), 1);
}

fn summary_file(id: &str, relative: &str) -> crate::query::search_db::FileRecord {
    crate::query::search_db::FileRecord {
        id: id.to_string(),
        absolute_path: format!("/repo/{relative}"),
        relative_path: relative.to_string(),
        root_path: "/repo".to_string(),
        size_bytes: 64,
        last_modified_time: 100,
        kind: Some("code".to_string()),
        format: "rust".to_string(),
        content_hash: None,
        index_status: Some("indexed".to_string()),
        fail_count: 0,
        last_error: None,
    }
}

fn summary_fragment(
    id: &str,
    name: &str,
    doc: &str,
    text: &str,
    start_line: usize,
) -> crate::extractor::PreparedFragment {
    use crate::extractor::{FragmentMetadata, FragmentRange, PreparedFragment};
    PreparedFragment {
        id: id.to_string(),
        content_text: text.to_string(),
        embedding_text: None,
        range: FragmentRange {
            start_line,
            end_line: start_line + 2,
            start_offset: 0,
            end_offset: text.len(),
        },
        group: None,
        metadata: Some(FragmentMetadata::Code {
            symbol_type: crate::search_types::CodeSymbolType::Function,
            symbol_name: Some(name.to_string()),
            scope: None,
            node_type: "function_item".to_string(),
            signature: Some(format!("fn {name}()")),
            doc: Some(doc.to_string()),
            modifiers: Vec::new(),
        }),
        calls: Vec::new(),
    }
}

fn summary_block(node_key: &str, text: &str) -> crate::ast_parser::CommentBlock {
    crate::ast_parser::CommentBlock {
        node_key: node_key.to_string(),
        node_kind: "function_item".to_string(),
        name: node_key.to_string(),
        scope: String::new(),
        start_byte: 0,
        end_byte: text.len(),
        start_line: 1,
        end_line: 1,
        text: text.to_string(),
        comment_hash: common_core::hash::blake3_hex(text.as_bytes()),
    }
}

fn seed_summary_index() -> crate::query::search_db::GuidanceSearchDb {
    use crate::query::writer::{FragmentWriter, VectorPolicy};
    let db = crate::query::search_db::GuidanceSearchDb::open_in_memory().expect("db");
    let fragments = vec![
        summary_fragment("fa", "alpha", "Adds one", "fn alpha() {}", 1),
        summary_fragment("fb", "beta", "Removes two", "fn beta() {}", 4),
        crate::extractor::code::module_fragment_for(
            "f",
            "f.rs",
            &[summary_block("$file", "Crate helpers overview")],
        )
        .expect("module fragment"),
    ];
    let blocks = [
        summary_block("alpha", "Adds one"),
        summary_block("beta", "Removes two"),
        summary_block("$file", "Crate helpers overview"),
    ];
    FragmentWriter::write_items(
        &db,
        &summary_file("f", "lib.rs"),
        crate::search_types::FileKind::Code,
        &fragments,
        &blocks,
        &([] as [Vec<f32>; 0]),
        None,
        VectorPolicy::Optional,
    )
    .expect("commit");
    let fx = summary_fragment("fx", "oldfn", "Old words", "fn oldfn() {}", 1);
    FragmentWriter::write_items(
        &db,
        &summary_file("s", "stale.rs"),
        crate::search_types::FileKind::Code,
        &[fx],
        &[summary_block("oldfn", "Old words")],
        &[],
        None,
        VectorPolicy::Optional,
    )
    .expect("commit");
    let fu = summary_fragment("fu", "helper_fn", "", "fn helper_fn() {}", 1);
    FragmentWriter::write_items(
        &db,
        &summary_file("u", "util.rs"),
        crate::search_types::FileKind::Code,
        &[fu],
        &[],
        &([] as [Vec<f32>; 0]),
        None,
        VectorPolicy::Optional,
    )
    .expect("commit");
    let fq = summary_fragment("fq", "quick", "Qx", "fn quick() {}", 1);
    FragmentWriter::write_items(
        &db,
        &summary_file("t", "tiny.rs"),
        crate::search_types::FileKind::Code,
        &[fq],
        &[summary_block("quick", "Qx")],
        &([] as [Vec<f32>; 0]),
        None,
        VectorPolicy::Optional,
    )
    .expect("commit");
    db.replace_summaries(&[
        crate::query::search_db::SummaryRecord {
            fragment_id: "f#$file".to_string(),
            comment_hash: "hash-file".to_string(),
            model: "test-model".to_string(),
            prompt_version: 1,
            temperature: 0.0,
            seed: 42,
            summary: "Crate helpers overview.".to_string(),
            status: "ready".to_string(),
            generated_at: 1700000000000,
            authorized: false,
        },
        crate::query::search_db::SummaryRecord {
            fragment_id: "fa".to_string(),
            comment_hash: "hash-a".to_string(),
            model: "test-model".to_string(),
            prompt_version: 1,
            temperature: 0.0,
            seed: 42,
            summary: "Adds one to the total.".to_string(),
            status: "ready".to_string(),
            generated_at: 1700000000000,
            authorized: false,
        },
        crate::query::search_db::SummaryRecord {
            fragment_id: "fb".to_string(),
            comment_hash: "hash-b".to_string(),
            model: "test-model".to_string(),
            prompt_version: 1,
            temperature: 0.0,
            seed: 42,
            summary: "Removes two from the count.".to_string(),
            status: "ready".to_string(),
            generated_at: 1700000000000,
            authorized: false,
        },
        crate::query::search_db::SummaryRecord {
            fragment_id: "fx".to_string(),
            comment_hash: "hash-old".to_string(),
            model: "test-model".to_string(),
            prompt_version: 1,
            temperature: 0.0,
            seed: 42,
            summary: "Stale words here.".to_string(),
            status: "failed".to_string(),
            generated_at: 1700000000000,
            authorized: false,
        },
    ])
    .expect("summaries");
    db
}

fn summary_plan(query: &str) -> SearchPlan {
    SearchPlan {
        routes: vec![SearchPlanRoute {
            mode: SearchPlanRouteMode::Fts,
            query: query.to_string(),
        }],
        limit: Some(5),
        trace: true,
        ..Default::default()
    }
}

fn hit_ids(output: &crate::query::recall::RecallOutput) -> Vec<&str> {
    output
        .hits
        .iter()
        .map(|hit| hit.entity.id.as_str())
        .collect()
}

#[test]
fn summary_route_shadow_does_not_fuse() {
    use crate::query::db_storage::GuidanceDbStorage;
    use crate::query::recall::{RecallPolicy, SummaryMode, run_recall_with_policy};
    let db = seed_summary_index();
    let storage = GuidanceDbStorage::new(&db);
    let plan = summary_plan("total");
    let disabled = run_recall_with_policy(&plan, &storage, None, None, RecallPolicy::default())
        .expect("recall");
    let shadowed = run_recall_with_policy(
        &plan,
        &storage,
        None,
        None,
        RecallPolicy {
            summary: SummaryMode::Shadow,
            gate: crate::query::gate::RecallGate::default(),
            file_cap: None,
        },
    )
    .expect("recall");
    assert_eq!(hit_ids(&disabled), hit_ids(&shadowed));
    assert!(
        !shadowed
            .hits
            .iter()
            .flat_map(|hit| hit.trace.iter().flat_map(|trace| trace.recall.iter()))
            .any(|entry| entry.path == RecallPath::Summary),
        "shadow must not fuse summary evidence"
    );
}

#[test]
fn summary_route_act_adds_candidates() {
    use crate::query::db_storage::GuidanceDbStorage;
    use crate::query::recall::{RecallPolicy, SummaryMode, run_recall_with_policy};
    let db = seed_summary_index();
    let storage = GuidanceDbStorage::new(&db);
    let output = run_recall_with_policy(
        &summary_plan("total"),
        &storage,
        None,
        None,
        RecallPolicy {
            summary: SummaryMode::Act,
            gate: crate::query::gate::RecallGate::default(),
            file_cap: None,
        },
    )
    .expect("recall");
    assert_eq!(hit_ids(&output), vec!["fa"]);
    let trace = output.hits[0].trace.as_ref().expect("trace");
    assert!(
        trace
            .recall
            .iter()
            .any(|entry| entry.path == RecallPath::Summary && entry.found),
        "{trace:?}"
    );
    assert_eq!(
        output.hits[0].matched_by,
        crate::search_types::SearchMatchedBy::Summary
    );
}

#[test]
fn summary_route_citations_stay_source_only() {
    use crate::query::db_storage::GuidanceDbStorage;
    use crate::query::recall::{RecallPolicy, SummaryMode, run_recall_with_policy};
    let db = seed_summary_index();
    let storage = GuidanceDbStorage::new(&db);
    let output = run_recall_with_policy(
        &summary_plan("total"),
        &storage,
        None,
        None,
        RecallPolicy {
            summary: SummaryMode::Act,
            gate: crate::query::gate::RecallGate::default(),
            file_cap: None,
        },
    )
    .expect("recall");
    let hit = output.hits.first().expect("hit");
    for evidence in &hit.evidence {
        assert!(
            matches!(
                evidence.range,
                crate::search_types::FragmentSpan::Text { .. }
            ),
            "citations cite source ranges, never generated text: {evidence:?}"
        );
        if let crate::search_types::FragmentContent::Text { text } = &evidence.content {
            assert!(
                !text.contains("to the total"),
                "generated summary text must not masquerade as source: {text:?}"
            );
        }
    }
}

#[test]
fn summary_route_fts_needs_no_model() {
    use crate::query::db_storage::GuidanceDbStorage;
    let db = seed_summary_index();
    let storage = GuidanceDbStorage::new(&db);
    let hits = storage
        .search_summaries("total", 10, &crate::search_types::StorageFilter::default())
        .expect("search");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].fragment.id, "fa");
}

#[test]
fn summary_route_control_identifier_only_stays_deterministic() {
    use crate::query::db_storage::GuidanceDbStorage;
    use crate::query::recall::{RecallPolicy, SummaryMode, run_recall_with_policy};
    let db = seed_summary_index();
    let storage = GuidanceDbStorage::new(&db);
    let plan = summary_plan("helper_fn");
    let disabled = run_recall_with_policy(&plan, &storage, None, None, RecallPolicy::default())
        .expect("recall");
    let acted = run_recall_with_policy(
        &plan,
        &storage,
        None,
        None,
        RecallPolicy {
            summary: SummaryMode::Act,
            gate: crate::query::gate::RecallGate::default(),
            file_cap: None,
        },
    )
    .expect("recall");
    assert_eq!(hit_ids(&disabled), hit_ids(&acted));
    assert!(
        !acted
            .hits
            .iter()
            .flat_map(|hit| hit.trace.iter().flat_map(|trace| trace.recall.iter()))
            .any(|entry| entry.path == RecallPath::Summary && entry.found),
        "identifier-only queries must not fire the summary route"
    );
}

#[test]
fn summary_route_unavailable_rows_never_fire() {
    use crate::query::db_storage::GuidanceDbStorage;
    let db = seed_summary_index();
    let storage = GuidanceDbStorage::new(&db);
    let hits = storage
        .search_summaries("stale", 10, &crate::search_types::StorageFilter::default())
        .expect("search");
    assert!(
        hits.is_empty(),
        "failed summaries must never fire: {hits:?}"
    );
}

fn summary_corpus_path() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("corpora")
        .join("summary_index_seed.json")
}

#[test]
fn summary_route_corpus_loads() {
    use crate::query::recall::load_summary_corpus;
    let cases = load_summary_corpus(&summary_corpus_path()).expect("corpus loads");
    assert!(!cases.is_empty(), "corpus is not empty");
    assert!(
        cases.iter().any(|case| case.control),
        "corpus carries controls"
    );
    assert!(
        cases
            .iter()
            .any(|case| !case.control && !case.expected.is_empty()),
        "corpus carries expected targets"
    );
}

#[test]
fn summary_route_corpus_measures_zero_control_fires() {
    use crate::query::db_storage::GuidanceDbStorage;
    use crate::query::recall::{load_summary_corpus, measure_summary_recall};
    let db = seed_summary_index();
    let storage = GuidanceDbStorage::new(&db);
    let cases = load_summary_corpus(&summary_corpus_path()).expect("corpus loads");
    let report = measure_summary_recall(&storage, &cases, 10);
    assert_eq!(
        report.control_fires, 0,
        "controls must never fire: {report:?}"
    );
    assert!(report.fpr.abs() < f64::EPSILON, "{report:?}");
    assert!((report.precision - 1.0).abs() < f64::EPSILON, "{report:?}");
    assert!((report.recall - 1.0).abs() < f64::EPSILON, "{report:?}");
    assert!(report.support > 0, "{report:?}");
}

#[test]
fn summary_route_stale_hash_fails_freshness() {
    use crate::summary::summary_is_fresh;
    use fluent_types::{CommentSummary, OverlayStatus};
    let fresh = CommentSummary {
        text: "Adds one.".into(),
        comment_hash: "hash-a".to_string(),
        code_hash: String::new(),
        model: "test-model".into(),
        prompt_version: crate::summary::SUMMARY_PROMPT_VERSION,
        temperature: 0.0,
        seed: 42,
        generated_at: 1700000000000,
        status: OverlayStatus::Ready,
        failure_kind: None,
        failure_reason: None,
    };
    assert!(summary_is_fresh(&fresh, "hash-a", "", "test-model"));
    assert!(!summary_is_fresh(&fresh, "hash-b", "", "test-model"));
    assert!(!summary_is_fresh(&fresh, "hash-a", "", "other-model"));
    assert!(!summary_is_fresh(
        &fresh,
        "hash-a",
        "code-hash-a",
        "test-model"
    ));
}

#[test]
fn no_forced_symbol_route_on_mechanism_queries() {
    // M8.1 contract at the recall seam: a mechanism intent builds no
    // symbol-filtered routes. The plan's `prefer_symbol` comes from
    // intent (Symbol/Graph only), so a mechanism query with the flag
    // set still issues zero symbol-scoped storage calls.
    use crate::query::strategy::QueryIntent;
    use crate::read::intent::classify as classify_intent;
    let query = "how does the router decide where to rank code hits";
    assert_eq!(classify_intent(query), QueryIntent::HowTo);
    let scoped = matches!(
        classify_intent(query),
        QueryIntent::SingleIdentifier | QueryIntent::Graph
    );
    let storage = FakeStorage::new();
    let plan = SearchPlan {
        routes: vec![route(SearchPlanRouteMode::Fts, query)],
        prefer_symbol: Some(scoped),
        limit: Some(5),
        ..Default::default()
    };
    run_recall(&plan, &storage, None, None).expect("recall");
    let calls = storage.calls.lock().expect("calls");
    assert!(
        calls
            .fts
            .iter()
            .all(|(_, _, filter)| filter.symbol_names.is_empty()),
        "mechanism queries issue no symbol-scoped calls: {:?}",
        calls.fts
    );
    // Symbol intent keeps its filtered route through the same seam.
    let storage = FakeStorage::new();
    let plan = SearchPlan {
        routes: vec![route(SearchPlanRouteMode::Fts, "clean_build_cache")],
        prefer_symbol: Some(matches!(
            classify_intent("clean_build_cache"),
            QueryIntent::SingleIdentifier | QueryIntent::Graph
        )),
        limit: Some(5),
        ..Default::default()
    };
    run_recall(&plan, &storage, None, None).expect("recall");
    let calls = storage.calls.lock().expect("calls");
    assert!(
        calls
            .fts
            .iter()
            .any(|(_, _, filter)| !filter.symbol_names.is_empty()),
        "symbol queries keep the filtered route"
    );
}

// --- gate calibration (task-value vs confidence, measured separately) ---

#[test]
fn gate_narrows_grounded_hits_and_fails_open_off_topic() {
    use crate::query::gate::{RecallGate, scaled_min_terms};
    use crate::read::vocabulary::{ANSWER_FLOOR_COVERAGE, subject_coverage};
    // On-topic with a strict gate: the grounded hit stays, the rest drop.
    let storage = FakeStorage::new();
    let plan = SearchPlan {
        routes: vec![route(SearchPlanRouteMode::Fts, "alpha")],
        ..Default::default()
    };
    let policy = RecallPolicy {
        summary: SummaryMode::Disabled,
        gate: RecallGate {
            min_matched_terms: scaled_min_terms(1),
            vector_margin: 1.0,
            fail_open: true,
        },
        file_cap: None,
    };
    let output = run_recall_with_policy(&plan, &storage, None, None, policy).expect("recall");
    assert_eq!(
        output.hits.len(),
        1,
        "{:?}",
        output.hits.iter().map(|h| &h.entity.id).collect::<Vec<_>>()
    );
    assert_eq!(output.hits[0].entity.id, "entity-a");
    // Off-topic with a strict gate: the gate drops every candidate, so
    // fail-open serves the unfiltered set (recall never empties from
    // gating) — and the downstream answer floor refuses each hit, which
    // is the task-value axis doing its own job.
    let storage = FakeStorage::new();
    let query = "zebra xylophone";
    let plan = SearchPlan {
        routes: vec![route(SearchPlanRouteMode::Fts, query)],
        ..Default::default()
    };
    let policy = RecallPolicy {
        summary: SummaryMode::Disabled,
        gate: RecallGate {
            min_matched_terms: scaled_min_terms(2),
            vector_margin: 0.1,
            fail_open: true,
        },
        file_cap: None,
    };
    let output = run_recall_with_policy(&plan, &storage, None, None, policy).expect("recall");
    assert_eq!(
        output.hits.len(),
        3,
        "fail-open serves unfiltered: {:?}",
        output.hits.len()
    );
    for hit in &output.hits {
        let text = match &hit.entity.content {
            FragmentContent::Text { text } => text.clone(),
            FragmentContent::Image { .. } => String::new(),
        };
        assert!(
            subject_coverage(query, &text) < ANSWER_FLOOR_COVERAGE,
            "off-topic hit refused downstream: {text:?}"
        );
    }
}

#[test]
fn vector_only_plan_surfaces_reversed_neighbor() {
    // FakeStorage reverses entity order on the vector path, so a
    // vector-only plan must top-rank the FTS tail (entity-c) — the
    // vector arm contributes its own ordering, not an FTS echo.
    let storage = FakeStorage::new();
    let plan = SearchPlan {
        routes: vec![route(SearchPlanRouteMode::Vector, "semantic")],
        limit: Some(3),
        ..Default::default()
    };
    let output = run_recall(&plan, &storage, Some(&FakeEmbedder), None).expect("recall");
    assert_eq!(output.hits.len(), 3);
    assert_eq!(output.hits[0].entity.id, "entity-c");
    let calls = storage.calls.lock().expect("calls");
    assert_eq!(calls.vector.len(), 1);
    assert!(calls.fts.is_empty());
}

#[test]
fn fts_only_plan_ranks_opposite_of_vector_only() {
    // Companion to the vector-only golden: the FTS arm top-ranks the
    // row the vector arm ranks last, so fusing them is not an echo —
    // each arm contributes candidates the other buries.
    let storage = FakeStorage::new();
    let plan = SearchPlan {
        routes: vec![route(SearchPlanRouteMode::Fts, "semantic")],
        limit: Some(3),
        ..Default::default()
    };
    let output = run_recall(&plan, &storage, None, None).expect("recall");
    assert_eq!(output.hits.len(), 3);
    assert_eq!(output.hits[0].entity.id, "entity-a");
}

#[test]
fn floored_gate_narrows_fused_hits_without_empties() {
    // Gate-fusion interaction: the gate composes with fusion — a floor drops the
    // partially-grounded hits and keeps the fully-grounded one, and a
    // floor that would empty the set keeps everything (fail-open).
    // Default stays keep-all.
    use crate::query::db_storage::GuidanceDbStorage;
    use crate::query::recall::{RecallPolicy, run_recall_with_policy};
    use crate::query::writer::{FragmentWriter, VectorPolicy};
    let db = seed_summary_index();
    let both = summary_fragment("fc", "gamma", "alpha beta gamma", "alpha beta gamma", 7);
    FragmentWriter::write_items(
        &db,
        &summary_file("f", "lib.rs"),
        crate::search_types::FileKind::Code,
        &[both],
        &[summary_block("gamma", "alpha beta gamma")],
        &([] as [Vec<f32>; 0]),
        None,
        VectorPolicy::Optional,
    )
    .expect("commit");
    let storage = GuidanceDbStorage::new(&db);
    let plan = summary_plan("alpha beta");
    let floored = run_recall_with_policy(
        &plan,
        &storage,
        None,
        None,
        RecallPolicy {
            summary: crate::query::recall::SummaryMode::Disabled,
            gate: crate::query::gate::RecallGate {
                min_matched_terms: 2,
                vector_margin: 1.0,
                fail_open: true,
            },
            file_cap: None,
        },
    )
    .expect("recall");
    assert_eq!(
        hit_ids(&floored),
        vec!["fc"],
        "only fully-grounded survives"
    );
    let open = run_recall_with_policy(
        &plan,
        &storage,
        None,
        None,
        RecallPolicy {
            summary: crate::query::recall::SummaryMode::Disabled,
            gate: crate::query::gate::RecallGate {
                min_matched_terms: 99,
                vector_margin: 1.0,
                fail_open: true,
            },
            file_cap: None,
        },
    )
    .expect("recall");
    assert!(!open.hits.is_empty(), "would-empty keeps everything");
}

#[test]
fn term_gated_derives_floor_from_plan_terms() {
    use crate::query::gate::scaled_min_terms;
    use crate::query::recall::RecallPolicy;
    let plan = SearchPlan {
        routes: vec![
            SearchPlanRoute {
                mode: SearchPlanRouteMode::Fts,
                query: "PRIOR_BOOST swamps RRF error message".to_string(),
            },
            SearchPlanRoute {
                mode: SearchPlanRouteMode::Vector,
                query: "PRIOR_BOOST swamps RRF error message".to_string(),
            },
        ],
        ..Default::default()
    };
    let policy = RecallPolicy::term_gated(&plan);
    // Distinct significant terms across routes drive one shared floor;
    // the vector-margin axis stays keep-all (single-variable slice).
    let mut seen = std::collections::HashSet::new();
    let mut count = 0_usize;
    for route in &plan.routes {
        for term in crate::query::funnel::significant_terms(&route.query) {
            if seen.insert(term) {
                count += 1;
            }
        }
    }
    assert_eq!(policy.gate.min_matched_terms, scaled_min_terms(count));
    assert!(policy.gate.vector_margin >= 1.0);
    assert_eq!(policy.summary, crate::query::recall::SummaryMode::Disabled);
}

#[test]
fn term_gated_term_free_plan_stays_keep_all() {
    use crate::query::recall::RecallPolicy;
    let plan = SearchPlan {
        routes: vec![SearchPlanRoute {
            mode: SearchPlanRouteMode::Fts,
            query: "!!!".to_string(),
        }],
        ..Default::default()
    };
    assert!(
        RecallPolicy::term_gated(&plan).gate.is_keep_all(),
        "no significant terms means no floor"
    );
}

fn gated_plan() -> SearchPlan {
    SearchPlan {
        routes: vec![SearchPlanRoute {
            mode: SearchPlanRouteMode::Fts,
            query: "swamps RRF error message".to_string(),
        }],
        ..Default::default()
    }
}

#[test]
fn for_surface_matches_fuse_strictness() {
    // Moved (not copied) from the search shell: Fuse runs the term
    // floor strict — an all-junk set empties instead of citing junk.
    use crate::query::recall::{RecallPolicy, SearchMode};
    let plan = gated_plan();
    let policy = RecallPolicy::for_surface(&plan, SearchMode::Fuse);
    let derived = RecallPolicy::term_gated(&plan);
    assert_eq!(
        policy.gate.min_matched_terms,
        derived.gate.min_matched_terms
    );
    assert!(!policy.gate.fail_open);
    assert!(!policy.gate.is_keep_all());
}

#[test]
fn for_surface_grounds_fts_and_leaves_vector_raw() {
    // Same floor derivation as Fuse, but strict only on FTS: junk-only
    // FTS queries abstain, while Vector stays fail-open (a semantic
    // hit is supposed to mention no query terms, and the mode doubles
    // as the raw-ANN inspection path, so it never empties).
    use crate::query::recall::{RecallPolicy, SearchMode};
    let plan = gated_plan();
    let derived = RecallPolicy::term_gated(&plan);
    let fts = RecallPolicy::for_surface(&plan, SearchMode::Fts);
    assert_eq!(fts.gate.min_matched_terms, derived.gate.min_matched_terms);
    assert!(
        (fts.gate.vector_margin - derived.gate.vector_margin).abs() < f64::EPSILON,
        "margin unchanged by the move"
    );
    assert!(!fts.gate.fail_open);
    let vector = RecallPolicy::for_surface(&plan, SearchMode::Vector);
    assert_eq!(
        vector.gate.min_matched_terms,
        derived.gate.min_matched_terms
    );
    assert!(vector.gate.fail_open);
    // Rg never fuses: the inspection shell stays keep-all.
    assert!(
        RecallPolicy::for_surface(&plan, SearchMode::Rg)
            .gate
            .is_keep_all()
    );
}

#[test]
fn recall_reuses_cached_embeddings_across_calls() {
    // M3.1 wiring proof: `run_recall` embeds through the provider, so
    // a cached provider serves the second identical recall without
    // touching the backend. No prod change — the test pins the wiring.
    use fluent_llm::embeddings::{BatchEmbedding, CachedEmbeddingProvider, EmbeddingError};
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct CountingInner {
        calls: std::sync::Arc<AtomicUsize>,
    }
    impl fluent_llm::embeddings::EmbeddingProvider for CountingInner {
        fn name(&self) -> &'static str {
            "counting-m3"
        }
        fn dimensions(&self) -> u32 {
            2
        }
        fn embed(&self, _text: &str) -> Result<Vec<f32>, fluent_llm::embeddings::EmbeddingError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(vec![1.0, 0.0])
        }
        fn embed_batch(&self, texts: &[&str]) -> Result<BatchEmbedding, EmbeddingError> {
            for _ in texts {
                self.calls.fetch_add(1, Ordering::SeqCst);
            }
            Ok(BatchEmbedding {
                flat: texts.iter().flat_map(|_| [1.0, 0.0]).collect(),
                count: texts.len(),
                dims: 2,
            })
        }
    }
    let calls = std::sync::Arc::new(AtomicUsize::new(0));
    let inner = CountingInner {
        calls: calls.clone(),
    };
    let cached = CachedEmbeddingProvider::new(inner);
    let storage = FakeStorage::new();
    let plan = SearchPlan {
        routes: vec![
            route(SearchPlanRouteMode::Vector, "semantic alpha"),
            route(SearchPlanRouteMode::Vector, "semantic alpha"),
        ],
        ..Default::default()
    };
    run_recall(&plan, &storage, Some(&cached), None).expect("first recall");
    let after_first = calls.load(Ordering::SeqCst);
    assert_eq!(after_first, 1, "one backend call for the duplicated text");
    run_recall(&plan, &storage, Some(&cached), None).expect("second recall");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        after_first,
        "second identical recall is fully cached"
    );
}

#[test]
fn recall_stays_correct_under_concurrent_embedding() {
    // M3.2: threads racing the same recall get identical results with
    // no panic or deadlock. Duplicate backend compute under a race is
    // a documented benign outcome (exact key-equality reuse, shared
    // allocation), so this asserts correctness, never single-compute.
    let plan = SearchPlan {
        routes: vec![route(SearchPlanRouteMode::Vector, "semantic alpha")],
        ..Default::default()
    };
    let storage = FakeStorage::new();
    let embedder = FakeEmbedder;
    let first = run_recall(&plan, &storage, Some(&embedder), None).expect("recall");
    let first_ids: Vec<String> = first.hits.iter().map(|h| h.entity.id.clone()).collect();
    std::thread::scope(|scope| {
        for _ in 0..4 {
            let (plan_ref, storage_ref, embedder_ref, first_ref) =
                (&plan, &storage, &embedder, &first_ids);
            scope.spawn(move || {
                let output = run_recall(plan_ref, storage_ref, Some(embedder_ref), None)
                    .expect("concurrent recall");
                let ids: Vec<String> = output.hits.iter().map(|h| h.entity.id.clone()).collect();
                assert_eq!(ids, *first_ref, "identical hits under race");
            });
        }
    });
}

#[test]
fn recall_cache_on_matches_cache_off_with_fewer_backend_calls() {
    // M11.1 A/A: the same plans through the raw backend (cache off)
    // and the cached provider (cache on) must agree hit-for-hit,
    // while the cached arm issues one backend call per distinct text.
    // Backend call counts are the wall-clock proxy (this env is too
    // noisy for timing asserts); the CALIBRATION line carries the
    // numbers for the DECISIONS entry.
    use fluent_llm::embeddings::{BatchEmbedding, CachedEmbeddingProvider, EmbeddingError};
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct CountingInner {
        calls: std::sync::Arc<AtomicUsize>,
    }
    impl fluent_llm::embeddings::EmbeddingProvider for CountingInner {
        fn name(&self) -> &'static str {
            "counting-m11"
        }
        fn dimensions(&self) -> u32 {
            2
        }
        fn embed(&self, _text: &str) -> Result<Vec<f32>, fluent_llm::embeddings::EmbeddingError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(vec![1.0, 0.0])
        }
        fn embed_batch(&self, texts: &[&str]) -> Result<BatchEmbedding, EmbeddingError> {
            for _ in texts {
                self.calls.fetch_add(1, Ordering::SeqCst);
            }
            Ok(BatchEmbedding {
                flat: texts.iter().flat_map(|_| [1.0, 0.0]).collect(),
                count: texts.len(),
                dims: 2,
            })
        }
    }
    let plan = SearchPlan {
        routes: vec![
            route(SearchPlanRouteMode::Vector, "semantic alpha"),
            route(SearchPlanRouteMode::Vector, "semantic alpha"),
            route(SearchPlanRouteMode::Vector, "semantic beta"),
        ],
        ..Default::default()
    };
    let storage = FakeStorage::new();
    let off_calls = std::sync::Arc::new(AtomicUsize::new(0));
    let off_output = run_recall(
        &plan,
        &storage,
        Some(&CountingInner {
            calls: off_calls.clone(),
        }),
        None,
    )
    .expect("cache-off recall");
    let on_calls = std::sync::Arc::new(AtomicUsize::new(0));
    let cached = CachedEmbeddingProvider::new(CountingInner {
        calls: on_calls.clone(),
    });
    let on_output = run_recall(&plan, &storage, Some(&cached), None).expect("cache-on recall");
    let off_ids: Vec<String> = off_output
        .hits
        .iter()
        .map(|h| h.entity.id.clone())
        .collect();
    let on_ids: Vec<String> = on_output.hits.iter().map(|h| h.entity.id.clone()).collect();
    // Recall agreement: identical hit sequences either way.
    assert_eq!(on_ids, off_ids, "cache must not move recall");
    let off = off_calls.load(Ordering::SeqCst);
    let on = on_calls.load(Ordering::SeqCst);
    eprintln!("CALIBRATION recall cache-off backend calls={off} cache-on={on}");
    // Wall-clock proxy: the cached arm computes each distinct text
    // once (2: alpha + beta); the raw arm recomputes every route.
    assert_eq!(on, 2, "one backend call per distinct text, got {on}");
    assert!(
        off > on,
        "cache-off must do strictly more work: {off} vs {on}"
    );
}

#[test]
fn for_surface_fuse_caps_files_at_one_per_file() {
    use crate::query::recall::{RecallPolicy, SearchMode};
    // M2 calibration pins K=1 on the serving Fuse path: best row per
    // file, backfilled; hermetic Default stays uncapped.
    let plan = SearchPlan {
        routes: vec![route(SearchPlanRouteMode::Fts, "alpha")],
        ..Default::default()
    };
    let policy = RecallPolicy::for_surface(&plan, SearchMode::Fuse);
    assert_eq!(policy.file_cap, Some(1));
    assert_eq!(RecallPolicy::default().file_cap, None);
}
