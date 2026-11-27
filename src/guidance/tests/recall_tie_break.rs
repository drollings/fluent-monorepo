//! Shadow ANN tie-break: lexically-tied exact-name candidates get
//! text-vector scores logged in stats without reordering. Failing
//! first: ties record scores, order holds, absent/failing backends
//! degrade to empty scores.

use crate::query::recall::{
    RecallError, RecallPolicy, RecallStorage, SearchMode, run_recall_with_policy,
};
use crate::search_types::{
    CodeSymbolType, Entity, EntityFragment, EntityMetadata, FileInfo, FragmentContent,
    FragmentSpan, SearchPlan, SearchPlanRoute, SearchPlanRouteMode, StorageFilter, StorageHit,
};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Debug, Clone)]
struct TieEntity {
    id: &'static str,
    file_id: &'static str,
    symbol: &'static str,
}

const TIED: [TieEntity; 2] = [
    TieEntity {
        id: "tie-a",
        file_id: "file-a",
        symbol: "run_ladder",
    },
    TieEntity {
        id: "tie-b",
        file_id: "file-b",
        symbol: "run_ladder",
    },
];

const DISTINCT: [TieEntity; 2] = [
    TieEntity {
        id: "ent-a",
        file_id: "file-a",
        symbol: "alpha_thing",
    },
    TieEntity {
        id: "ent-b",
        file_id: "file-b",
        symbol: "beta_thing",
    },
];

fn tie_file(id: &str) -> FileInfo {
    FileInfo {
        id: id.to_string(),
        absolute_path: format!("/repo/{id}.rs"),
        relative_path: format!("{id}.rs"),
        root_path: "/repo".to_string(),
        size_bytes: 10,
        last_modified_time: 100,
        content_hash: None,
        kind: Some(crate::search_types::FileKind::Code),
        format: "rust".to_string(),
        index_status: None,
    }
}

fn tie_fragment(entity: &TieEntity) -> EntityFragment {
    EntityFragment {
        id: entity.id.to_string(),
        group: None,
        file_id: entity.file_id.to_string(),
        range: FragmentSpan::Text {
            start_line: 1,
            end_line: 3,
            start_offset: 0,
            end_offset: 30,
        },
        content: FragmentContent::Text {
            text: format!("fn {}() {{}}", entity.symbol),
        },
        metadata: Some(EntityMetadata::Code {
            symbol_type: CodeSymbolType::Function,
            symbol_name: Some(entity.symbol.to_string()),
            scope: None,
            node_type: Some("function_item".to_string()),
            signature: Some(format!("fn {}()", entity.symbol)),
            doc: None,
            modifiers: vec![],
        }),
    }
}

fn tie_entity(entity: &TieEntity) -> Entity {
    Entity {
        id: entity.id.to_string(),
        file_id: entity.file_id.to_string(),
        range: FragmentSpan::File,
        content: FragmentContent::Text {
            text: String::new(),
        },
        metadata: None,
    }
}

struct TieStorage {
    entities: Vec<TieEntity>,
    vector_scores: Mutex<Vec<(&'static str, f64)>>,
    fail_vector: bool,
}

impl TieStorage {
    fn tied() -> Self {
        Self {
            entities: TIED.to_vec(),
            vector_scores: Mutex::new(vec![("tie-a", 0.9), ("tie-b", 0.1)]),
            fail_vector: false,
        }
    }

    fn distinct() -> Self {
        Self {
            entities: DISTINCT.to_vec(),
            vector_scores: Mutex::new(vec![("ent-a", 0.9), ("ent-b", 0.1)]),
            fail_vector: false,
        }
    }
}

impl RecallStorage for TieStorage {
    fn list_files(&self) -> Result<Vec<FileInfo>, RecallError> {
        Ok(vec![tie_file("file-a"), tie_file("file-b")])
    }

    fn search_fts(
        &self,
        _query: &str,
        limit: usize,
        _filter: &StorageFilter,
    ) -> Result<Vec<StorageHit>, RecallError> {
        Ok(self
            .entities
            .iter()
            .take(limit)
            .enumerate()
            .map(|(index, entity)| StorageHit {
                fragment: tie_fragment(entity),
                file: tie_file(entity.file_id),
                rank: index + 1,
                score: 1.0 - index as f64 * 0.1,
            })
            .collect())
    }

    fn search_vector(
        &self,
        _embedding: &[f32],
        limit: usize,
        _filter: &StorageFilter,
    ) -> Result<Vec<StorageHit>, RecallError> {
        if self.fail_vector {
            return Err(RecallError::Db("vector down".to_string()));
        }
        let scores = self.vector_scores.lock().expect("scores");
        Ok(scores
            .iter()
            .take(limit)
            .enumerate()
            .map(|(index, (id, score))| {
                let entity = self.entities.iter().find(|e| e.id == *id).expect("entity");
                StorageHit {
                    fragment: tie_fragment(entity),
                    file: tie_file(entity.file_id),
                    rank: index + 1,
                    score: *score,
                }
            })
            .collect())
    }

    fn search_lemmas(
        &self,
        _lemmas: &[String],
        _limit: usize,
        _filter: &StorageFilter,
    ) -> Result<Vec<StorageHit>, RecallError> {
        Ok(Vec::new())
    }

    fn get_entity(&self, entity_id: &str) -> Result<Option<(Entity, FileInfo)>, RecallError> {
        Ok(self
            .entities
            .iter()
            .find(|e| e.id == entity_id)
            .map(|e| (tie_entity(e), tie_file(e.file_id))))
    }

    fn list_entities_by_file(
        &self,
        _file_id: &str,
    ) -> Result<Vec<(Entity, FileInfo)>, RecallError> {
        Ok(Vec::new())
    }
}

struct CountingEmbedder {
    calls: AtomicUsize,
}

impl CountingEmbedder {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
        }
    }
}

impl fluent_llm::embeddings::EmbeddingProvider for CountingEmbedder {
    fn name(&self) -> &'static str {
        "counting-tie"
    }

    fn dimensions(&self) -> u32 {
        8
    }

    fn embed(&self, _text: &str) -> Result<Vec<f32>, fluent_llm::embeddings::EmbeddingError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(vec![0.0; 8])
    }

    fn embed_batch(
        &self,
        texts: &[&str],
    ) -> Result<fluent_llm::embeddings::BatchEmbedding, fluent_llm::embeddings::EmbeddingError>
    {
        Ok(fluent_llm::embeddings::BatchEmbedding {
            count: texts.len(),
            dims: 8,
            flat: vec![0.0; texts.len() * 8],
        })
    }
}

fn fused_plan(query: &str) -> SearchPlan {
    SearchPlan {
        routes: vec![SearchPlanRoute {
            mode: SearchPlanRouteMode::Fts,
            query: query.to_string(),
        }],
        limit: Some(10),
        trace: false,
        ..Default::default()
    }
}

#[test]
fn tied_exact_names_record_ann_scores_without_reorder() {
    let storage = TieStorage::tied();
    let embedder = CountingEmbedder::new();
    let plan = fused_plan("run_ladder");
    let mut policy = RecallPolicy::for_surface(&plan, SearchMode::Fuse);
    policy.file_cap = None;
    let output =
        run_recall_with_policy(&plan, &storage, Some(&embedder), None, policy).expect("recall");
    let ids: Vec<&str> = output
        .hits
        .iter()
        .map(|hit| hit.entity.id.as_str())
        .collect();
    assert_eq!(ids, vec!["tie-a", "tie-b"], "shadow never reorders");
    assert_eq!(
        output.stats.tie_break,
        vec![("tie-a".to_string(), 0.9), ("tie-b".to_string(), 0.1)],
        "tied scores logged without reordering"
    );
    assert_eq!(embedder.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn distinct_symbols_record_no_scores_and_skip_embedding() {
    let storage = TieStorage::distinct();
    let embedder = CountingEmbedder::new();
    let plan = fused_plan("alpha_thing beta_thing");
    let mut policy = RecallPolicy::for_surface(&plan, SearchMode::Fuse);
    policy.file_cap = None;
    let output =
        run_recall_with_policy(&plan, &storage, Some(&embedder), None, policy).expect("recall");
    assert!(!output.hits.is_empty());
    assert!(output.stats.tie_break.is_empty());
    assert_eq!(
        embedder.calls.load(Ordering::SeqCst),
        0,
        "no tie means no model call"
    );
}

#[test]
fn missing_embedder_degrades_to_empty_scores() {
    let storage = TieStorage::tied();
    let plan = fused_plan("run_ladder");
    let mut policy = RecallPolicy::for_surface(&plan, SearchMode::Fuse);
    policy.file_cap = None;
    let output = run_recall_with_policy(&plan, &storage, None, None, policy).expect("recall");
    assert_eq!(output.hits.len(), 2, "lexical recall unaffected");
    assert!(output.stats.tie_break.is_empty());
}

#[test]
fn failing_vector_backend_keeps_lexical_hits() {
    let mut storage = TieStorage::tied();
    storage.fail_vector = true;
    let embedder = CountingEmbedder::new();
    let plan = fused_plan("run_ladder");
    let mut policy = RecallPolicy::for_surface(&plan, SearchMode::Fuse);
    policy.file_cap = None;
    let output =
        run_recall_with_policy(&plan, &storage, Some(&embedder), None, policy).expect("recall");
    assert_eq!(output.hits.len(), 2, "fail-open keeps lexical hits");
    assert!(output.stats.tie_break.is_empty());
}
