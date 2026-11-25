//! Ladder dispatch contract: ordered rungs with abstention flow.
//! Rung 1 (precise FTS) wins when it grounds; later rungs never run.
//! Rung 2 (corroborated phrases) runs only on rung-1 abstention;
//! rung 3 (vector) only on rungs 1–2 abstention; all empty abstains.
//! Included via `#[path]` forwarder in `query/recall.rs`.

use super::*;
use crate::query::recall::{RecallPolicy, RecallStorage, SearchMode};
use crate::search_types::{
    Entity, EntityFragment, FileInfo, FragmentContent, FragmentSpan, RecallPath, StorageFilter,
    StorageHit,
};
use std::collections::HashMap;
use std::sync::{atomic::AtomicUsize, atomic::Ordering, Mutex};

fn file(id: &str) -> FileInfo {
    FileInfo {
        id: id.to_string(),
        absolute_path: format!("/repo/{id}.rs"),
        relative_path: format!("{id}.rs"),
        root_path: "/repo".to_string(),
        size_bytes: 64,
        last_modified_time: 100,
        content_hash: None,
        kind: Some(crate::search_types::FileKind::Code),
        format: "rust".to_string(),
        index_status: None,
    }
}

fn fragment(id: &str, file_id: &str, text: &str) -> EntityFragment {
    EntityFragment {
        id: id.to_string(),
        group: None,
        file_id: file_id.to_string(),
        range: FragmentSpan::File,
        content: FragmentContent::Text {
            text: text.to_string(),
        },
        metadata: None,
    }
}

fn entity(id: &str, file_id: &str, text: &str) -> Entity {
    Entity {
        id: id.to_string(),
        file_id: file_id.to_string(),
        range: FragmentSpan::File,
        content: FragmentContent::Text {
            text: text.to_string(),
        },
        metadata: None,
    }
}

/// Scripted recall backend: FTS/vector hits and phrase postings are
/// staged per test; every call is recorded for rung-skip proofs.
struct ScriptedStorage {
    fts_hits: Mutex<Vec<StorageHit>>,
    vector_hits: Mutex<Vec<StorageHit>>,
    concept_hits: Mutex<Vec<StorageHit>>,
    phrases: Mutex<HashMap<String, Vec<String>>>,
    entities: Mutex<HashMap<String, (Entity, FileInfo)>>,
    calls: Mutex<Vec<&'static str>>,
}

impl ScriptedStorage {
    fn new() -> Self {
        Self {
            fts_hits: Mutex::new(Vec::new()),
            vector_hits: Mutex::new(Vec::new()),
            concept_hits: Mutex::new(Vec::new()),
            phrases: Mutex::new(HashMap::new()),
            entities: Mutex::new(HashMap::new()),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn recorded(&self, name: &'static str) {
        self.calls.lock().expect("calls").push(name);
    }

    fn count(&self, name: &'static str) -> usize {
        self.calls
            .lock()
            .expect("calls")
            .iter()
            .filter(|call| **call == name)
            .count()
    }
}

impl RecallStorage for ScriptedStorage {
    fn list_files(&self) -> Result<Vec<FileInfo>, RecallError> {
        Ok(vec![file("f")])
    }

    fn search_fts(
        &self,
        _query: &str,
        limit: usize,
        _filter: &StorageFilter,
    ) -> Result<Vec<StorageHit>, RecallError> {
        self.recorded("fts");
        Ok(self
            .fts_hits
            .lock()
            .expect("fts")
            .iter()
            .take(limit)
            .cloned()
            .collect())
    }

    fn search_vector(
        &self,
        _embedding: &[f32],
        limit: usize,
        _filter: &StorageFilter,
    ) -> Result<Vec<StorageHit>, RecallError> {
        self.recorded("vector");
        Ok(self
            .vector_hits
            .lock()
            .expect("vector")
            .iter()
            .take(limit)
            .cloned()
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

    fn phrases_for_entity(&self, entity_id: &str) -> Result<Vec<String>, RecallError> {
        Ok(self
            .phrases
            .lock()
            .expect("phrases")
            .get(entity_id)
            .cloned()
            .unwrap_or_default())
    }

    fn phrases_for_entities(
        &self,
        entity_ids: &[String],
    ) -> Result<HashMap<String, Vec<String>>, RecallError> {
        self.recorded("phrases");
        let phrases = self.phrases.lock().expect("phrases");
        Ok(entity_ids
            .iter()
            .map(|id| {
                (
                    id.clone(),
                    phrases.get(id).cloned().unwrap_or_default(),
                )
            })
            .collect())
    }

    fn search_phrases(
        &self,
        subwords: &[String],
        limit: usize,
        _filter: &StorageFilter,
    ) -> Result<Vec<StorageHit>, RecallError> {
        self.recorded("search_phrases");
        // Mirror the DB rule: entities whose phrase set covers every
        // subword (whole-token), in entity-id order, bounded.
        let phrases = self.phrases.lock().expect("phrases");
        let mut ids: Vec<&String> = phrases
            .iter()
            .filter(|(_, owned)| {
                subwords.iter().all(|sub| {
                    owned.iter().any(|phrase| {
                        phrase.split_whitespace().any(|token| token == sub)
                    })
                })
            })
            .map(|(id, _)| id)
            .collect();
        ids.sort();
        let entities = self.entities.lock().expect("entities");
        Ok(ids
            .into_iter()
            .take(limit)
            .filter_map(|id| {
                entities.get(id).map(|(entity, file)| StorageHit {
                    fragment: EntityFragment {
                        id: entity.id.clone(),
                        group: None,
                        file_id: entity.file_id.clone(),
                        range: FragmentSpan::File,
                        content: entity.content.clone(),
                        metadata: None,
                    },
                    file: file.clone(),
                    rank: 1,
                    score: 1.0,
                })
            })
            .collect())
    }

    fn search_concepts(
        &self,
        _query: &[f32],
        limit: usize,
        _filter: &StorageFilter,
    ) -> Result<Vec<StorageHit>, RecallError> {
        self.recorded("concepts");
        Ok(self
            .concept_hits
            .lock()
            .expect("concepts")
            .iter()
            .take(limit)
            .cloned()
            .collect())
    }

    fn get_entity(&self, entity_id: &str) -> Result<Option<(Entity, FileInfo)>, RecallError> {
        Ok(self
            .entities
            .lock()
            .expect("entities")
            .get(entity_id)
            .cloned())
    }

    fn list_entities_by_file(
        &self,
        _file_id: &str,
    ) -> Result<Vec<(Entity, FileInfo)>, RecallError> {
        Ok(Vec::new())
    }
}

/// Embedding provider that counts calls: rung-skip proofs assert
/// zero embeddings when precise rungs ground.
struct CountingEmbedder {
    calls: AtomicUsize,
}

impl CountingEmbedder {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
        }
    }

    fn count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl fluent_llm::embeddings::EmbeddingProvider for CountingEmbedder {
    fn name(&self) -> &'static str {
        "counting"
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
    ) -> Result<
        fluent_llm::embeddings::BatchEmbedding,
        fluent_llm::embeddings::EmbeddingError,
    > {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(fluent_llm::embeddings::BatchEmbedding {
            count: texts.len(),
            dims: 8,
            flat: vec![0.0; texts.len() * 8],
        })
    }
}

fn fuse_plan(query: &str) -> crate::search_types::SearchPlan {
    use crate::search_types::{SearchPlanRoute, SearchPlanRouteMode};
    // Fused shape built explicitly: the translator gates the Vector
    // route on conceptual intent, but the ladder tests need the
    // fused shape regardless of the fixture query's intent.
    crate::search_types::SearchPlan {
        routes: vec![
            SearchPlanRoute {
                mode: SearchPlanRouteMode::Fts,
                query: query.to_string(),
            },
            SearchPlanRoute {
                mode: SearchPlanRouteMode::Vector,
                query: query.to_string(),
            },
        ],
        limit: Some(10),
        trace: true,
        ..Default::default()
    }
}

fn fuse_policy(plan: &crate::search_types::SearchPlan) -> RecallPolicy {
    RecallPolicy::for_surface(plan, SearchMode::Fuse)
}

fn hit(id: &str, text: &str, path: RecallPath) -> StorageHit {
    let _ = path;
    StorageHit {
        fragment: fragment(id, "f", text),
        file: file("f"),
        rank: 1,
        score: 1.0,
    }
}

#[test]
fn rung_skip_leaves_embedder_untouched_on_grounded_query() {
    // FTS grounds "alpha": the vector rung must never run — no
    // embedding call, no vector storage call — while hits serve.
    let storage = ScriptedStorage::new();
    storage
        .fts_hits
        .lock()
        .expect("fts")
        .push(hit("a", "alpha mentions alpha", RecallPath::Fts));
    let embedder = CountingEmbedder::new();
    let plan = fuse_plan("alpha");
    let output = crate::query::recall::run_recall_with_policy(
        &plan,
        &storage,
        Some(&embedder),
        None,
        fuse_policy(&plan),
    )
    .expect("recall");
    assert!(!output.hits.is_empty(), "precise rung serves");
    assert_eq!(embedder.count(), 0, "no embedding on grounded query");
    assert_eq!(storage.count("vector"), 0, "vector rung never runs");
    assert!(
        storage.count("fts") >= 1,
        "precise rung runs (adaptive depth may repeat)"
    );
}

#[test]
fn abstention_flow_serves_corroborated_partial_when_precise_abstains() {
    // FTS text carries no query terms (gate drops it), but the
    // entity's phrases cover the query: rung 2 serves with phrase
    // evidence while the embedder stays untouched.
    let storage = ScriptedStorage::new();
    storage
        .fts_hits
        .lock()
        .expect("fts")
        .push(hit("a", "zzz qq", RecallPath::Fts));
    storage
        .entities
        .lock()
        .expect("entities")
        .insert("a".to_string(), (entity("a", "f", "zzz qq"), file("f")));
    storage
        .phrases
        .lock()
        .expect("phrases")
        .insert("a".to_string(), vec!["alpha helper".to_string()]);
    let embedder = CountingEmbedder::new();
    let plan = fuse_plan("alpha helper");
    let output = crate::query::recall::run_recall_with_policy(
        &plan,
        &storage,
        Some(&embedder),
        None,
        fuse_policy(&plan),
    )
    .expect("recall");
    assert_eq!(output.hits.len(), 1, "rung 2 serves one: {output:?}");
    assert_eq!(output.hits[0].entity.id, "a");
    assert_eq!(
        output.hits[0].matched_by,
        crate::search_types::SearchMatchedBy::Corroborated,
        "rung-2 hits carry the corroborated label"
    );
    assert!(
        output.hits[0]
            .evidence
            .iter()
            .any(|evidence| evidence.path == RecallPath::Phrase),
        "phrase evidence marks the rung: {:?}",
        output.hits[0].evidence
    );
    assert_eq!(embedder.count(), 0, "vector rung never runs");
}

#[test]
fn single_lexical_plan_still_reaches_phrase_rung_on_abstention() {
    // No Vector route anywhere (explicit lexical surface): rung 1
    // abstains, rung 2 still corroborates, rung 3 cannot exist.
    use crate::search_types::{SearchPlan, SearchPlanRoute, SearchPlanRouteMode};
    let storage = ScriptedStorage::new();
    storage
        .fts_hits
        .lock()
        .expect("fts")
        .push(hit("a", "zzz qq", RecallPath::Fts));
    storage
        .entities
        .lock()
        .expect("entities")
        .insert("a".to_string(), (entity("a", "f", "zzz qq"), file("f")));
    storage
        .phrases
        .lock()
        .expect("phrases")
        .insert("a".to_string(), vec!["alpha helper".to_string()]);
    let embedder = CountingEmbedder::new();
    let plan = SearchPlan {
        routes: vec![SearchPlanRoute {
            mode: SearchPlanRouteMode::Fts,
            query: "alpha helper".to_string(),
        }],
        limit: Some(10),
        trace: true,
        ..Default::default()
    };
    let output = crate::query::recall::run_recall_with_policy(
        &plan,
        &storage,
        Some(&embedder),
        None,
        RecallPolicy::for_surface(&plan, SearchMode::Fts),
    )
    .expect("recall");
    assert_eq!(output.hits.len(), 1, "rung 2 serves: {output:?}");
    assert_eq!(
        output.hits[0].matched_by,
        crate::search_types::SearchMatchedBy::Corroborated
    );
    assert_eq!(storage.count("concepts"), 0, "no concept rung");
}

#[test]
fn abstention_flow_falls_through_to_vector_only_when_nothing_corroborates() {
    // Neither precise nor phrase rungs ground: the concept rung
    // runs (no model needed) and serves its hits.
    let storage = ScriptedStorage::new();
    storage
        .concept_hits
        .lock()
        .expect("concepts")
        .push(hit("v", "zzz qq", RecallPath::Vector));
    storage
        .entities
        .lock()
        .expect("entities")
        .insert("v".to_string(), (entity("v", "f", "zzz qq"), file("f")));
    let embedder = CountingEmbedder::new();
    let plan = fuse_plan("alpha helper");
    let policy = RecallPolicy::for_surface(&plan, SearchMode::Fuse);
    let output = crate::query::recall::run_recall_with_policy(
        &plan,
        &storage,
        Some(&embedder),
        None,
        policy,
    )
    .expect("recall");
    assert_eq!(output.hits.len(), 1, "concept rung serves: {output:?}");
    assert_eq!(embedder.count(), 0, "concept rung needs no model");
    assert_eq!(storage.count("vector"), 0, "raw vector path never runs");
    assert_eq!(storage.count("concepts"), 1, "concept rung runs once");
}

#[test]
fn honest_abstention_when_every_rung_is_empty() {
    // FTS empty, no phrases, no vector hits, embedder present but
    // with nothing to embed for: recall abstains honestly.
    let storage = ScriptedStorage::new();
    let embedder = CountingEmbedder::new();
    let plan = fuse_plan("alpha helper");
    let output = crate::query::recall::run_recall_with_policy(
        &plan,
        &storage,
        Some(&embedder),
        None,
        fuse_policy(&plan),
    )
    .expect("recall");
    assert!(output.hits.is_empty(), "all empty abstains: {output:?}");
}
