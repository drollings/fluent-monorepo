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
//! bulk `decide_all` + `decide_all_cached` over `Decider::decide_batch_requests`;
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
pub mod systemone;
pub mod transport;
pub mod types;
pub mod wvr;

pub use backend::{
    BatchFuture, DecideBackend, DecideRequest, DecisionOption, ScriptedDecideBackend,
};

pub use breaker::DecisionBreaker;
pub use bridge::{
    replay_shadow_log, ReplayItem, ReplayOutcome, ShadowBridge, ShadowJob, ShadowWork,
    ShutdownOutcome,
};
pub use bulk::{
    aggregate_rotations, bulk_filter, bulk_rerank, bulk_route, decide_aggregated, decide_all,
    decide_all_cached, decide_all_default, decide_all_with_pool, filter_noul, rank_score,
    rotation_agreement, route_choice, route_hierarchical, DecidePool,
};
pub use cache::{CacheKeyInput, DecisionCache};
pub use canary::{canary_signature, canary_suite, verify_canary, CanaryCase, CanaryDrift};
#[allow(deprecated)]
pub use dag::decide_with_ladder_dag;
pub use dag::ladder_plan;
pub use eval::{
    control_fires, emit_point_artifact, evaluate_point, gate_for_point, render_point_table,
    ScoredCase,
};
pub use flow::{
    descend_tree, match_arm, match_arm_many, rerank_items, semantic_if, DescentOutcome, FlowAsk,
    RerankItem, TreeLevel,
};
pub use ladder::decide;
#[allow(deprecated)]
pub use ladder::{decide_with_ladder, decide_with_ladder_sanitized};
pub use logic::{
    dispatch, dispatch_component, filter_set, handler_fn, mask_and, mask_and_truncating, mask_not,
    mask_or, mask_or_truncating, partition_set, semantic_all, semantic_any,
    semantic_any_with_stats, sort_positions, sort_positions_with_prompt, switch, switch_many,
    switch_ref, switch_stable, try_mask_and, try_mask_not, try_mask_or, FilterFallback,
    MaskLenError, Ranked, SetItem, SortItem, SwitchFn, VArm, VTable, MAX_LOGIC_BATCH,
};
pub use registry::{
    authorize, authorize_advisory, authorize_pinned, gate_for_point_with, CalibrationRegistry,
    CalibrationStatus, CaseOrigin, CaseProvenance, Corpus, CorpusProvenance, GateParams,
    GateReport, RegistryEntry,
};
pub use rungs::{LadderInputs, ModelRung, Rung, Supervision, PREFIX_WAVE_SIZE};
pub use shadow::{instrumented_shadow, shadow_adapter, ShadowLog, ShadowOutcome};
#[allow(deprecated)]
pub use supervised_ladder::{decide_with_supervised_ladder, supervised_ladder_plan};
pub use supervised_ladder::{
    supervise_pure_pipeline, LadderCacheUnit, LadderFallbackUnit, LadderRuleUnit,
    SupervisedPureOutcome,
};
pub use systemone::{batch_body, decision_from_answer, SystemOneBackend, SystemOneSupport};
pub use transport::{
    anonymize_hook, AuditSink, DecisionAudit, DecisionProbe, DecisionTransport, PreparedPrompt,
    RedactHook, SanitizeUnit,
};

pub use decode::{allowed_token_mass, decode_choice, decode_noul, decode_score, match_text_label};
pub use prompts::{PackError, PromptPack};
pub use question::{
    render_prompt, rotated_options, DecisionOptions, Question, QuestionError, QuestionSpec,
    MAX_DECISION_OPTIONS, MAX_DECISION_PROMPT_BYTES,
};
pub use types::{
    decide_noul_verdict, decide_score_verdict, decide_verdict, normalized_inverse_entropy,
    noul_p_yes, score_moment, Decision, DecisionError, DecisionKind, ScoreMoment, ThresholdError,
    ThresholdSet, UnknownDecisionKind, Verdict, confidence_act,
};
pub use wvr::{DecodeDecisionUnit, PolicyVerdictUnit, RenderQuestionUnit};
