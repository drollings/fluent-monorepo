//! Concept-lift calibration: concept-rung versus lexical-only recall
//! on a fixed hermetic index, with unrelated controls that must not
//! gain. Included via `#[path]` forwarder, per repo convention. No
//! endpoint: deterministic concept vectors stand in for any model;
//! corpus-scale ANN agreement runs soak-gated elsewhere.

use crate::query::gate::RecallGate;
use crate::query::recall::{
    run_recall_with_policy, RecallOutput, RecallPolicy, RecallStorage, SummaryMode,
};
use crate::search_types::{
    Entity, EntityFragment, FileInfo, FragmentContent, FragmentSpan, SearchPlan, SearchPlanRoute,
    SearchPlanRouteMode, StorageFilter, StorageHit,
};
use std::sync::Mutex;

struct LiftEntity {
    id: &'static str,
    file_id: &'static str,
    content: &'static str,
}

const ENTITIES: [LiftEntity; 3] = [
    LiftEntity {
        id: "entity-a",
        file_id: "file-a",
        content: "alpha router packet flow",
    },
    LiftEntity {
        id: "entity-b",
        file_id: "file-b",
        content: "beta scheduler lane queue",
    },
    LiftEntity {
        id: "entity-c",
        file_id: "file-c",
        content: "gamma ledger journal record",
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

fn tokens_of(query: &str) -> Vec<String> {
    query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|token| token.len() >= 3)
        .map(str::to_lowercase)
        .collect()
}

struct LiftStorage {
    fts_calls: Mutex<usize>,
    concept_calls: Mutex<usize>,
}

impl LiftStorage {
    fn new() -> Self {
        Self {
            fts_calls: Mutex::new(0),
            concept_calls: Mutex::new(0),
        }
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
        _embedding: &[f32],
        _limit: usize,
        _filter: &StorageFilter,
    ) -> Result<Vec<StorageHit>, crate::query::recall::RecallError> {
        Ok(Vec::new())
    }

    fn search_concepts(
        &self,
        query: &[f32],
        limit: usize,
        _filter: &StorageFilter,
    ) -> Result<Vec<StorageHit>, crate::query::recall::RecallError> {
        use crate::query::concept_vector::cosine_similarity;
        *self.concept_calls.lock().expect("calls") += 1;
        let mut scored: Vec<(&LiftEntity, f32)> = ENTITIES
            .iter()
            .map(|entity| {
                let vector = crate::query::concept_vector::concept_vector(
                    &crate::query::canonical::concept_subwords(entity.content),
                );
                (entity, cosine_similarity(query, &vector))
            })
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

fn plan_lexical(query: &str) -> SearchPlan {
    SearchPlan {
        routes: vec![SearchPlanRoute {
            mode: SearchPlanRouteMode::Fts,
            query: query.to_string(),
        }],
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
    // Same intent, camel-cased wording: the paraphrase shares no FTS
    // token with the indexed text (the tokenizer fuses camel), so
    // lexical-only recall misses and the concept rung finds. The
    // unrelated control gains nothing either way.
    let paraphrase = "alphaPacketFlow";
    let control = "zebra xylophone";
    let off = RecallPolicy {
        summary: SummaryMode::Disabled,
        gate: RecallGate::default(),
        file_cap: None,
    };
    let storage = LiftStorage::new();
    let off_paraphrase =
        run_recall_with_policy(&plan_lexical(paraphrase), &storage, None, None, off)
            .expect("recall");
    assert!(
        !hit_ids(&off_paraphrase).contains(&"entity-a"),
        "lexical-only misses the paraphrase: {:?}",
        hit_ids(&off_paraphrase)
    );
    let storage = LiftStorage::new();
    let on_paraphrase =
        run_recall_with_policy(&plan_for(paraphrase), &storage, None, None, off)
            .expect("recall");
    assert!(
        hit_ids(&on_paraphrase).contains(&"entity-a"),
        "concept rung finds the paraphrase: {:?}",
        hit_ids(&on_paraphrase)
    );
    let storage = LiftStorage::new();
    let off_control =
        run_recall_with_policy(&plan_lexical(control), &storage, None, None, off)
            .expect("recall");
    let storage = LiftStorage::new();
    let on_control =
        run_recall_with_policy(&plan_for(control), &storage, None, None, off).expect("recall");
    assert_eq!(
        hit_ids(&off_control),
        hit_ids(&on_control),
        "control gains nothing from concepts"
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
        file_cap: None,
    };
    let storage = LiftStorage::new();
    let output = run_recall_with_policy(
        &plan_for("alpha router"),
        &storage,
        None,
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
    // The control's concept vector is unrelated to every entity:
    // the concept rung runs (proving the path executes) but the
    // floor holds and nothing lifts.
    let off = RecallPolicy {
        summary: SummaryMode::Disabled,
        gate: RecallGate::default(),
        file_cap: None,
    };
    let storage = LiftStorage::new();
    let off_control =
        run_recall_with_policy(&plan_for("zebra xylophone"), &storage, None, None, off)
            .expect("recall");
    assert_eq!(
        hit_ids(&off_control),
        Vec::<&str>::new(),
        "control abstains: {:?}",
        hit_ids(&off_control)
    );
    assert!(*storage.concept_calls.lock().expect("calls") > 0);
}
