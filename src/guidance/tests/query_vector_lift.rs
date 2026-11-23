//! Paraphrase-lift calibration: vector-on versus vector-off recall on a
//! fixed hermetic index, with unrelated controls that must not gain.
//! Included via `#[path]` forwarder, per repo convention. No endpoint:
//! a keyword-axis stub embedder stands in for the model; the live-model
//! paraphrase measurement runs outside CI (see the module docs in
//! `query::gate` and the M11 roadmap entry for the command).

use crate::query::gate::RecallGate;
use crate::query::recall::{
    run_recall_with_policy, RecallOutput, RecallPolicy, RecallStorage, SummaryMode,
};
use crate::search_types::{
    Entity, EntityFragment, FileInfo, FragmentContent, FragmentSpan, SearchPlan, SearchPlanRoute,
    SearchPlanRouteMode, StorageFilter, StorageHit,
};
use fluent_llm::embeddings::{BatchEmbedding, EmbeddingError, EmbeddingProvider};
use std::sync::Mutex;

struct LiftEntity {
    id: &'static str,
    file_id: &'static str,
    content: &'static str,
    vector: [f32; 2],
}

const ENTITIES: [LiftEntity; 3] = [
    LiftEntity {
        id: "entity-a",
        file_id: "file-a",
        content: "alpha router packet flow",
        vector: [1.0, 0.0],
    },
    LiftEntity {
        id: "entity-b",
        file_id: "file-b",
        content: "beta scheduler lane queue",
        vector: [0.0, 1.0],
    },
    LiftEntity {
        id: "entity-c",
        file_id: "file-c",
        content: "gamma ledger journal record",
        vector: [0.7, 0.7],
    },
];

fn lift_file(entity: &LiftEntity) -> FileInfo {
    FileInfo {
        id: entity.file_id.to_string(),
        absolute_path: format!("/repo/{}.rs", entity.file_id),
        relative_path: format!("{}.rs", entity.file_id),
        root_path: "/repo".to_string(),
        size_bytes: 10,
        last_modified_time: 100,
        content_hash: None,
        kind: None,
        format: "rust".to_string(),
        index_status: None,
    }
}

fn lift_fragment(entity: &LiftEntity) -> EntityFragment {
    EntityFragment {
        id: entity.id.to_string(),
        group: None,
        file_id: entity.file_id.to_string(),
        range: FragmentSpan::File,
        content: FragmentContent::Text {
            text: entity.content.to_string(),
        },
        metadata: None,
    }
}

/// Keyword-axis stub: routing/packet words ride axis 0, scheduling/lane
/// words ride axis 1, everything else is the zero vector (no signal,
/// so the vector route declines exactly like a missing embedder).
struct AxisEmbedder;

impl AxisEmbedder {
    fn axis(text: &str) -> [f32; 2] {
        let fold = text.to_lowercase();
        let has = |words: &[&str]| -> bool { words.iter().any(|w| fold.contains(w)) };
        let x = has(&["alpha", "router", "packet", "routed", "routing"]);
        let y = has(&["beta", "schedul", "lane", "queue"]);
        match (x, y) {
            (true, false) => [1.0, 0.0],
            (false, true) => [0.0, 1.0],
            (true, true) => [0.7, 0.7],
            (false, false) => [0.0, 0.0],
        }
    }
}

impl EmbeddingProvider for AxisEmbedder {
    fn name(&self) -> &'static str {
        "axis-stub"
    }

    fn dimensions(&self) -> u32 {
        2
    }

    fn embed(&self, text: &str) -> Result<Vec<f32>, EmbeddingError> {
        let axis = Self::axis(text);
        if axis == [0.0, 0.0] {
            return Ok(Vec::new());
        }
        Ok(axis.to_vec())
    }

    fn embed_batch(&self, texts: &[&str]) -> Result<BatchEmbedding, EmbeddingError> {
        let mut flat = Vec::new();
        let mut count = 0;
        for text in texts {
            let axis = Self::axis(text);
            if axis != [0.0, 0.0] {
                flat.extend_from_slice(&axis);
                count += 1;
            }
        }
        Ok(BatchEmbedding {
            flat,
            count,
            dims: 2,
        })
    }
}

fn tokens_of(query: &str) -> Vec<String> {
    query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|token| token.len() >= 3)
        .map(str::to_lowercase)
        .collect()
}

struct LiftStorage {
    fts_calls: Mutex<usize>,
    vector_calls: Mutex<usize>,
}

impl LiftStorage {
    fn new() -> Self {
        Self {
            fts_calls: Mutex::new(0),
            vector_calls: Mutex::new(0),
        }
    }
}

fn cosine(a: &[f32], b: [f32; 2]) -> f32 {
    let dot = a[0] * b[0] + a[1] * b[1];
    let norm = (a[0] * a[0] + a[1] * a[1]).sqrt();
    if norm == 0.0 {
        0.0
    } else {
        dot / norm
    }
}

impl RecallStorage for LiftStorage {
    fn list_files(&self) -> Result<Vec<FileInfo>, crate::query::recall::RecallError> {
        Ok(ENTITIES.iter().map(lift_file).collect())
    }

    fn search_fts(
        &self,
        query: &str,
        limit: usize,
        _filter: &StorageFilter,
    ) -> Result<Vec<StorageHit>, crate::query::recall::RecallError> {
        *self.fts_calls.lock().expect("calls") += 1;
        let tokens = tokens_of(query);
        let mut out = Vec::new();
        for entity in &ENTITIES {
            if tokens.iter().any(|token| entity.content.contains(token)) {
                out.push(StorageHit {
                    fragment: lift_fragment(entity),
                    file: lift_file(entity),
                    rank: out.len() + 1,
                    score: 1.0 - out.len() as f64 * 0.1,
                });
            }
            if out.len() >= limit {
                break;
            }
        }
        Ok(out)
    }

    fn search_vector(
        &self,
        embedding: &[f32],
        limit: usize,
        _filter: &StorageFilter,
    ) -> Result<Vec<StorageHit>, crate::query::recall::RecallError> {
        *self.vector_calls.lock().expect("calls") += 1;
        let mut scored: Vec<(&LiftEntity, f32)> = ENTITIES
            .iter()
            .map(|entity| (entity, cosine(embedding, entity.vector)))
            .filter(|(_, sim)| *sim > 0.5)
            .collect();
        scored.sort_by(|a, b| b.1.total_cmp(&a.1));
        Ok(scored
            .into_iter()
            .take(limit)
            .enumerate()
            .map(|(index, (entity, sim))| StorageHit {
                fragment: lift_fragment(entity),
                file: lift_file(entity),
                rank: index + 1,
                score: f64::from(sim),
            })
            .collect())
    }

    fn search_lemmas(
        &self,
        _lemmas: &[String],
        _limit: usize,
        _filter: &StorageFilter,
    ) -> Result<Vec<StorageHit>, crate::query::recall::RecallError> {
        Ok(Vec::new())
    }

    fn get_entity(
        &self,
        entity_id: &str,
    ) -> Result<Option<(Entity, FileInfo)>, crate::query::recall::RecallError> {
        Ok(ENTITIES.iter().find(|e| e.id == entity_id).map(|entity| {
            (
                Entity {
                    id: entity.id.to_string(),
                    file_id: entity.file_id.to_string(),
                    range: FragmentSpan::File,
                    content: FragmentContent::Text {
                        text: entity.content.to_string(),
                    },
                    metadata: None,
                },
                lift_file(entity),
            )
        }))
    }

    fn list_entities_by_file(
        &self,
        file_id: &str,
    ) -> Result<Vec<(Entity, FileInfo)>, crate::query::recall::RecallError> {
        Ok(ENTITIES
            .iter()
            .filter(|e| e.file_id == file_id)
            .map(|entity| {
                (
                    Entity {
                        id: entity.id.to_string(),
                        file_id: entity.file_id.to_string(),
                        range: FragmentSpan::File,
                        content: FragmentContent::Text {
                            text: entity.content.to_string(),
                        },
                        metadata: None,
                    },
                    lift_file(entity),
                )
            })
            .collect())
    }
}

fn plan_for(query: &str) -> SearchPlan {
    SearchPlan {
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
        ..Default::default()
    }
}

fn hit_ids(output: &RecallOutput) -> Vec<&str> {
    output
        .hits
        .iter()
        .map(|hit| hit.entity.id.as_str())
        .collect()
}

#[test]
fn paraphrase_lifts_recall_without_control_lift() {
    // Same intent, different wording: the paraphrase shares no FTS
    // token with the indexed text, so lexical-only recall misses and
    // vector-on recall finds. The unrelated control gains nothing
    // either way.
    let paraphrase = "how do packets get routed";
    let control = "zebra xylophone";
    let off = RecallPolicy {
        summary: SummaryMode::Disabled,
        gate: RecallGate::default(),
    };
    let storage = LiftStorage::new();
    let off_paraphrase =
        run_recall_with_policy(&plan_for(paraphrase), &storage, None, None, off).expect("recall");
    assert!(
        !hit_ids(&off_paraphrase).contains(&"entity-a"),
        "lexical-only misses the paraphrase: {:?}",
        hit_ids(&off_paraphrase)
    );
    let storage = LiftStorage::new();
    let embedder = AxisEmbedder;
    let on_paraphrase =
        run_recall_with_policy(&plan_for(paraphrase), &storage, Some(&embedder), None, off)
            .expect("recall");
    assert!(
        hit_ids(&on_paraphrase).contains(&"entity-a"),
        "vector-on finds the paraphrase: {:?}",
        hit_ids(&on_paraphrase)
    );
    let storage = LiftStorage::new();
    let off_control =
        run_recall_with_policy(&plan_for(control), &storage, None, None, off).expect("recall");
    let storage = LiftStorage::new();
    let on_control =
        run_recall_with_policy(&plan_for(control), &storage, Some(&embedder), None, off)
            .expect("recall");
    assert_eq!(
        hit_ids(&off_control),
        hit_ids(&on_control),
        "control gains nothing from vectors"
    );
    assert!(
        !hit_ids(&on_control).contains(&"entity-a"),
        "control never surfaces the grounded hit: {:?}",
        hit_ids(&on_control)
    );
}

#[test]
fn exact_queries_keep_working_with_vectors_on() {
    // No regression axis: queries the lexical index already answers
    // keep answering with the vector rung enabled.
    let on = RecallPolicy {
        summary: SummaryMode::Disabled,
        gate: RecallGate::default(),
    };
    let storage = LiftStorage::new();
    let embedder = AxisEmbedder;
    let output = run_recall_with_policy(
        &plan_for("alpha router"),
        &storage,
        Some(&embedder),
        None,
        on,
    )
    .expect("recall");
    assert!(
        hit_ids(&output).contains(&"entity-a"),
        "exact query still grounded: {:?}",
        hit_ids(&output)
    );
}

#[test]
fn competing_control_vector_does_not_lift_without_grounding() {
    struct FarControlEmbedder;
    impl EmbeddingProvider for FarControlEmbedder {
        fn name(&self) -> &'static str {
            "far-control-stub"
        }
        fn dimensions(&self) -> u32 {
            2
        }
        fn embed(&self, text: &str) -> Result<Vec<f32>, EmbeddingError> {
            if text.contains("zebra") {
                return Ok(vec![-1.0, 0.0]);
            }
            AxisEmbedder::axis(text);
            let axis = AxisEmbedder::axis(text);
            if axis == [0.0, 0.0] {
                return Ok(Vec::new());
            }
            Ok(axis.to_vec())
        }
        fn embed_batch(&self, texts: &[&str]) -> Result<BatchEmbedding, EmbeddingError> {
            let mut flat = Vec::new();
            let mut count = 0;
            for text in texts {
                let v = self.embed(text)?;
                if !v.is_empty() {
                    flat.extend_from_slice(&v);
                    count += 1;
                }
            }
            Ok(BatchEmbedding {
                flat,
                count,
                dims: 2,
            })
        }
    }
    let off = RecallPolicy {
        summary: SummaryMode::Disabled,
        gate: RecallGate::default(),
    };
    let storage = LiftStorage::new();
    let off_control =
        run_recall_with_policy(&plan_for("zebra xylophone"), &storage, None, None, off)
            .expect("recall");
    let storage = LiftStorage::new();
    let embedder = FarControlEmbedder;
    let on_control = run_recall_with_policy(
        &plan_for("zebra xylophone"),
        &storage,
        Some(&embedder),
        None,
        off,
    )
    .expect("recall");
    assert_eq!(
        hit_ids(&off_control),
        hit_ids(&on_control),
        "far control competes but must not lift"
    );
    assert!(*storage.vector_calls.lock().expect("calls") > 0);
}
