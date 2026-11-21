use super::*;
use crate::query::db_storage::GuidanceDbStorage;
use crate::query::ingest::ingest_text_file;
use crate::query::llm_filter::{LlmFilter, NoopLlmFilter};
use crate::query::search_backend::SearchContext;
use crate::search_types::FileInfo;
use crate::tests::common::make_test_doc;

// Deterministic 2-D embedder: texts mentioning "alpha" point at [1,0],
// everything else at [0,1] — the `FakeEmbeddingModel` role.

struct TestEmbedder;

impl fluent_llm::embeddings::EmbeddingProvider for TestEmbedder {
    fn name(&self) -> &'static str {
        "test-embedder"
    }

    fn dimensions(&self) -> u32 {
        2
    }

    fn embed(&self, text: &str) -> Result<Vec<f32>, fluent_llm::embeddings::EmbeddingError> {
        Ok(if text.to_lowercase().contains("alpha") {
            vec![1.0, 0.0]
        } else {
            vec![0.0, 1.0]
        })
    }

    fn embed_batch(
        &self,
        texts: &[&str],
    ) -> Result<fluent_llm::embeddings::BatchEmbedding, fluent_llm::embeddings::EmbeddingError>
    {
        let mut flat = Vec::with_capacity(texts.len() * 2);
        for text in texts {
            flat.extend(self.embed(text)?);
        }
        Ok(fluent_llm::embeddings::BatchEmbedding {
            flat,
            count: texts.len(),
            dims: 2,
        })
    }
}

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

#[test]
fn vector_backend_ranks_by_embedding_similarity() {
    let db = crate::query::search_db::GuidanceSearchDb::open_in_memory().expect("db");
    let embedder = TestEmbedder;
    ingest_text_file(
        &db,
        &file_info("file-a", "src/a.ts"),
        "export function AlphaSymbol() { return 1; }\n",
        Some(&embedder),
        None,
    )
    .expect("ingest a");
    ingest_text_file(
        &db,
        &file_info("file-b", "src/b.ts"),
        "export function BetaSymbol() { return 2; }\n",
        Some(&embedder),
        None,
    )
    .expect("ingest b");
    let storage = GuidanceDbStorage::new(&db);
    let filter = LlmFilter::new(Some(Box::new(NoopLlmFilter)));
    let ctx = SearchContext {
        storage: None,
        embedder: None,
        nlp: None,
        llm_filter: &filter,
        concept_store: None,
    };
    let backend = VectorBackend {
        storage: &storage,
        embedder: Some(&embedder),
        limit: 5,
    };
    let stages = backend
        .search("alpha query", &make_test_doc(), &ctx)
        .expect("search");
    assert!(!stages.is_empty(), "expected non-empty");
    assert_eq!(stages[0].source, "src/a.ts");
}

#[test]
fn vector_backend_declines_without_an_embedder() {
    let db = crate::query::search_db::GuidanceSearchDb::open_in_memory().expect("db");
    let storage = GuidanceDbStorage::new(&db);
    let filter = LlmFilter::new(Some(Box::new(NoopLlmFilter)));
    let ctx = SearchContext {
        storage: None,
        embedder: None,
        nlp: None,
        llm_filter: &filter,
        concept_store: None,
    };
    let backend = VectorBackend {
        storage: &storage,
        embedder: None,
        limit: 5,
    };
    // Empty index + no embedder → NoResults (L3 degradation, not an error).
    let result = backend.search("anything", &make_test_doc(), &ctx);
    assert!(matches!(
        result,
        Err(crate::query_engine::QueryEngineError::NoResults)
    ));
}

#[test]
fn vector_route_is_empty_without_stored_vectors() {
    // The CLI refuses `--vector` loudly when no vectors are stored;
    // this pins the recall side: an unembedded index yields nothing
    // from the vector route.
    use crate::query::db_storage::GuidanceDbStorage;
    use crate::query::recall::run_recall;
    use crate::search_types::{SearchPlan, SearchPlanRoute, SearchPlanRouteMode};
    let db = crate::query::search_db::GuidanceSearchDb::open_in_memory().expect("db");
    db.upsert_fragments(
        &crate::query::search_db::FileRecord {
            id: "file-a".to_string(),
            absolute_path: "/repo/src/a.rs".to_string(),
            relative_path: "src/a.rs".to_string(),
            root_path: "/repo".to_string(),
            size_bytes: 100,
            last_modified_time: 100,
            kind: Some("code".to_string()),
            format: "rust".to_string(),
            content_hash: None,
            index_status: Some("indexed".to_string()),
            fail_count: 0,
            last_error: None,
        },
        &[crate::query::search_db::FragmentRecord {
            id: "fn".to_string(),
            group: None,
            file_id: "file-a".to_string(),
            range_json: "{\"kind\":\"item\"}".to_string(),
            content_kind: "text".to_string(),
            content_text: Some("fn alpha() {}".to_string()),
            cjk_text: String::new(),
            symbol_type: Some("function".to_string()),
            symbol_name: Some("alpha".to_string()),
            scope: None,
            signature: Some("fn alpha()".to_string()),
            doc: None,
            modifiers: String::new(),
            heading: None,
            heading_level: None,
            embedding: None,
        }],
        &[],
    )
    .expect("seed");
    assert_eq!(db.embedded_fragment_count().expect("count"), 0);
    let storage = GuidanceDbStorage::new(&db);
    let plan = SearchPlan {
        routes: vec![SearchPlanRoute {
            mode: SearchPlanRouteMode::Vector,
            query: "alpha".to_string(),
        }],
        trace: true,
        limit: Some(5),
        ..Default::default()
    };
    let output = run_recall(&plan, &storage, Some(&TestEmbedder), None).expect("recall");
    assert!(
        output.hits.is_empty(),
        "unembedded index yields no vector hits: {:?}",
        output.hits
    );
}

#[test]
fn vector_route_marks_hits_with_a_vector_trace_when_ready() {
    // Backfilled vectors feed the vector route end to end: the hit
    // carries `matched_by: vector` plus its trace when requested.
    use crate::query::db_storage::GuidanceDbStorage;
    use crate::query::recall::run_recall;
    use crate::search_types::{SearchMatchedBy, SearchPlan, SearchPlanRoute, SearchPlanRouteMode};
    let db = crate::query::search_db::GuidanceSearchDb::open_in_memory().expect("db");
    db.upsert_fragments(
        &crate::query::search_db::FileRecord {
            id: "file-a".to_string(),
            absolute_path: "/repo/src/a.rs".to_string(),
            relative_path: "src/a.rs".to_string(),
            root_path: "/repo".to_string(),
            size_bytes: 100,
            last_modified_time: 100,
            kind: Some("code".to_string()),
            format: "rust".to_string(),
            content_hash: None,
            index_status: Some("indexed".to_string()),
            fail_count: 0,
            last_error: None,
        },
        &[crate::query::search_db::FragmentRecord {
            id: "fn".to_string(),
            group: None,
            file_id: "file-a".to_string(),
            range_json: "{\"kind\":\"item\"}".to_string(),
            content_kind: "text".to_string(),
            content_text: Some("fn alpha() {}".to_string()),
            cjk_text: String::new(),
            symbol_type: Some("function".to_string()),
            symbol_name: Some("alpha".to_string()),
            scope: None,
            signature: Some("fn alpha()".to_string()),
            doc: None,
            modifiers: String::new(),
            heading: None,
            heading_level: None,
            embedding: None,
        }],
        &[],
    )
    .expect("seed");
    crate::index_pipeline::backfill_fragment_embeddings(
        &db,
        Some(&TestEmbedder),
        &crate::index_pipeline::IndexOptions::default(),
    )
    .expect("backfill");
    assert_eq!(db.embedded_fragment_count().expect("count"), 1);
    let storage = GuidanceDbStorage::new(&db);
    let plan = SearchPlan {
        routes: vec![SearchPlanRoute {
            mode: SearchPlanRouteMode::Vector,
            query: "alpha".to_string(),
        }],
        trace: true,
        limit: Some(5),
        ..Default::default()
    };
    let output = run_recall(&plan, &storage, Some(&TestEmbedder), None).expect("recall");
    assert_eq!(output.hits.len(), 1, "{output:?}");
    assert_eq!(
        output.hits[0].matched_by,
        SearchMatchedBy::Vector,
        "{output:?}"
    );
    assert!(output.hits[0].trace.is_some(), "{output:?}");
}
