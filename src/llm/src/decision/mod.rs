//! Decision-model support: bounded Choice/Score/Noul judgments.
//!
//! Pure parts (prompt rendering, decoding, policy) stay synchronous and
//! side-effect free; all network I/O lives in the native-async decide seam.
//!
//! Canonical surface (aliases delegate, never duplicate):
//! chat `chat_complete_async` + `chat_complete_with_extras_async`;
//! `client::block_on` (alias `embeddings::block_on_provider`);
//! wire merge `openai::apply_params` over config merge
//! `client::transport::merge_extra_params`;
//! bulk `decide_bulk` + `decide_bulk_requests` over `Decider::decide_batch_requests`;
//! ladder `decide` (shims `decide_with_ladder*`, `decide_with_ladder_dag`,
//! `supervised_ladder_plan` delegate to it);
//! ergonomics `flow::{semantic_if,match_arm,rerank_items,descend_tree}` +
//! `logic::{switch,filter_set,sort_positions}` (`match_arm` is the
//! index-returning `switch` case; `route_*` are pure post-processors).

pub mod backend;
pub mod breaker;
pub mod bridge;
pub mod bulk;
pub mod cache;
pub mod canary;
pub mod dag;
pub mod decode;
pub mod eval;
pub mod flow;
pub mod ladder;
pub mod logic;
pub mod prompts;
pub mod question;
pub mod registry;
pub mod rungs;
pub mod shadow;
pub mod supervised_ladder;
pub mod sync_judge;
pub mod systemone;
pub mod transport;
pub mod types;
pub mod wvr;

pub use backend::{
    BatchFuture, DecideBackend, DecideRequest, DecisionOption, ScriptedDecideBackend,
};

pub use breaker::DecisionBreaker;
pub use bridge::{
    ReplayItem, ReplayOutcome, ShadowBridge, ShadowJob, ShadowWork, ShutdownOutcome,
    replay_shadow_log,
};
pub use bulk::{
    BulkAdmission, BulkCache, BulkPool, DecidePool, aggregate_rotations, bulk_filter, bulk_rerank,
    bulk_route, decide_aggregated, decide_all, decide_all_cached, decide_all_cached_with_pool,
    decide_all_default, decide_all_with_pool, decide_all_with_pool_bounded, decide_bulk,
    decide_bulk_requests, decide_requests_with_pool, decide_requests_with_pool_wait, filter_noul,
    rank_score, rotation_agreement, route_choice, route_hierarchical,
};
pub use cache::{CacheKeyInput, DecisionCache};
pub use canary::{CanaryCase, CanaryDrift, canary_signature, canary_suite, verify_canary};
#[allow(deprecated)]
pub use dag::decide_with_ladder_dag;
pub use dag::ladder_plan;
pub use eval::{
    ScoredCase, control_fires, emit_point_artifact, evaluate_point, gate_for_point,
    render_point_table,
};
pub use flow::{
    ArmOutcome, DescentOutcome, FlowAsk, RerankItem, SkipReason, TreeLevel, descend_tree,
    match_arm, match_arm_many, match_arm_reasoned, rerank_items, semantic_if, semantic_if_gated,
};
pub use ladder::{BatchRung, BatchRungOutcome, decide, decide_batch_with_ladder};
#[allow(deprecated)]
pub use ladder::{decide_with_ladder, decide_with_ladder_sanitized};
pub use logic::{
    FilterFallback, MAX_LOGIC_BATCH, MaskLenError, Ranked, SetItem, SortItem, SwitchFn,
    SwitchOutcome, VArm, VTable, dispatch, dispatch_component, filter_set, handler_fn, mask_and,
    mask_and_truncating, mask_not, mask_or, mask_or_truncating, partition_set, semantic_all,
    semantic_any, semantic_any_with_stats, sort_positions, sort_positions_with_prompt, switch,
    switch_gated, switch_gated_reasoned, switch_many, switch_reasoned, switch_ref, switch_stable,
    try_mask_and, try_mask_not, try_mask_or,
};
pub use registry::{
    CalibratedGate, CalibrationRegistry, CalibrationStatus, CaseOrigin, CaseProvenance, Corpus,
    CorpusProvenance, GateParams, GateReport, RegistryEntry, authorize, authorize_advisory,
    authorize_pinned, authorize_unpinned, gate_for_point_with,
};
pub use rungs::{LadderInputs, ModelRung, PREFIX_WAVE_SIZE, Rung, Supervision};
pub use shadow::{ShadowLog, ShadowOutcome, instrumented_shadow, shadow_adapter};
pub use supervised_ladder::{
    LadderCacheUnit, LadderFallbackUnit, LadderRuleUnit, SupervisedPureOutcome,
    supervise_pure_pipeline,
};
#[allow(deprecated)]
pub use supervised_ladder::{decide_with_supervised_ladder, supervised_ladder_plan};
pub use sync_judge::SyncJudge;
pub use systemone::{
    ScoreWireSchema, SystemOneBackend, SystemOneConfig, SystemOneSupport, batch_body,
    batch_body_with_schema, decision_from_answer,
};
pub use transport::{
    AuditSink, DecisionAudit, DecisionProbe, DecisionTransport, PreparedPrompt, RedactHook,
    SanitizeUnit, anonymize_hook,
};

pub use decode::{
    DecodePolicy, allowed_token_mass, decode_choice, decode_choice_with_policy,
    decode_noul, decode_score, decode_score_with_policy, match_text_label,
};
pub use prompts::{PackError, PromptPack};
pub use question::{
    Ballot, DecisionOptions, MAX_DECISION_OPTIONS, MAX_DECISION_PROMPT_BYTES, Question,
    QuestionError, QuestionSpec, UnaskedReason, render_prompt, rotated_options, validate_ballot,
};
pub use types::{
    Decision, DecisionError, DecisionKind, ScoreMoment, ThresholdError, ThresholdSet,
    UnknownDecisionKind, Verdict, confidence_act, decide_noul_verdict, decide_score_verdict,
    decide_verdict, normalized_inverse_entropy, noul_p_yes, score_moment,
};
pub use wvr::{DecodeDecisionUnit, PolicyVerdictUnit, RenderQuestionUnit};
#[cfg(test)]
#[path = "../../tests/characterization.rs"]
mod characterization_tests;
