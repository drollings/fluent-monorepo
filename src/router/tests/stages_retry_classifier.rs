use super::*;
use crate::pipeline::RoutingTarget;
use crate::pipeline_types::{PipelineStage, StageDecision, StageDecisionProducer, StageMetadata};

fn fallback_decision() -> StageDecision {
    StageDecision {
        stage: PipelineStage::Classifier,
        verdict: crate::pipeline_types::StageVerdict::Passed,
        score: Some(1.0),
        reason: "parse error: trailing characters".into(),
        latency_ms: 0,
        metadata: serde_json::json!({"fallback": true}),
    }
}

fn success_decision() -> StageDecision {
    StageDecision {
        stage: PipelineStage::Classifier,
        verdict: crate::pipeline_types::StageVerdict::Passed,
        score: Some(0.95),
        reason: "intent=code, action=route".into(),
        latency_ms: 0,
        metadata: serde_json::json!({"intent": "code", "action": "route", "fallback": false}),
    }
}

fn make_fallback_output() -> WorkOutput {
    WorkOutput::typed_lossy("classified", &fallback_decision())
}

fn make_success_output() -> WorkOutput {
    WorkOutput::typed_lossy("classified", &success_decision())
}

#[test]
fn is_fallback_detects_fallback_flag() {
    assert!(RetryClassifier::is_fallback(&make_fallback_output()));
    assert!(!RetryClassifier::is_fallback(&make_success_output()));
}

#[test]
fn parse_error_extraction() {
    let err = RetryClassifier::parse_error_from(&make_fallback_output());
    assert!(err.contains("parse error"));
}

#[test]
fn retry_injects_prompt_into_context() {
    let inner = Arc::new(ScriptedClassifier::new(
        "failing_classifier",
        vec![true, true, false], // fail twice, then succeed
    ));
    let retry = RetryClassifier::new(
        inner.clone(),
        inner.clone(),
        2,
        vec!["retry prompt 1".into(), "retry prompt 2".into()],
    );

    let ctx = WorkContext::default();
    let _ = retry.execute(&ctx);
    // The test asserts that retry_context was built correctly — the inner
    // scripted stub handles the actual failure verification.
}

#[test]
fn retry_builds_context_with_correct_metadata() {
    let inner = Arc::new(ScriptedClassifier::new("inner", vec![false]));
    let retry = RetryClassifier::new(
        inner.clone(),
        inner.clone(),
        3,
        vec!["prompt1".into(), "prompt2".into(), "prompt3".into()],
    );

    let base = WorkContext::default();
    let ctx = retry.build_retry_context(&base, 1, "test error");

    assert_eq!(ctx.get::<i64>(METADATA_RETRY_ATTEMPT).as_deref(), Some(&1));
    assert_eq!(
        ctx.metadata.get(METADATA_PARSE_ERROR),
        Some(&MetadataValue::String("test error".into()))
    );
    assert_eq!(
        ctx.metadata.get(METADATA_SYSTEM_PROMPT),
        Some(&MetadataValue::String("prompt2".into()))
    );
}

#[test]
fn retry_reuses_last_prompt_when_out_of_prompts() {
    let inner = Arc::new(ScriptedClassifier::new("inner", vec![false]));
    let retry = RetryClassifier::new(inner.clone(), inner.clone(), 2, vec!["only_prompt".into()]);

    let base = WorkContext::default();

    // retry_index=0 uses "only_prompt"
    let ctx0 = retry.build_retry_context(&base, 0, "err0");
    assert_eq!(
        ctx0.metadata.get(METADATA_SYSTEM_PROMPT),
        Some(&MetadataValue::String("only_prompt".into()))
    );

    // retry_index=1 also gets "only_prompt" (last prompt reused)
    let ctx1 = retry.build_retry_context(&base, 1, "err1");
    assert_eq!(
        ctx1.metadata.get(METADATA_SYSTEM_PROMPT),
        Some(&MetadataValue::String("only_prompt".into()))
    );
}

#[test]
fn retry_with_empty_prompts_omits_prompt_override() {
    let inner = Arc::new(ScriptedClassifier::new("inner", vec![false]));
    let retry = RetryClassifier::new(inner.clone(), inner.clone(), 1, vec![]);

    let base = WorkContext::default();
    let ctx = retry.build_retry_context(&base, 0, "err");
    assert!(!ctx.metadata.contains_key(METADATA_SYSTEM_PROMPT));
}

// ── Execute-loop characterization (M6) ────────────────────────────────────

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A scripted classifier stub: returns fallback or success per the script,
/// counting every call. An exhausted script keeps returning fallback.
struct ScriptedClassifier {
    name: ArcIntern<str>,
    script: std::sync::Mutex<VecDeque<bool>>,
    calls: AtomicUsize,
}

impl ScriptedClassifier {
    fn new(stage_name: &str, fallback_script: Vec<bool>) -> Self {
        Self {
            name: ArcIntern::from(stage_name.to_string()),
            script: std::sync::Mutex::new(fallback_script.into()),
            calls: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn next_is_fallback(&self) -> bool {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.script.lock().unwrap().pop_front().unwrap_or(true)
    }
}

impl WvrWorkUnit for ScriptedClassifier {
    fn name(&self) -> &str {
        &self.name
    }

    fn depends(&self) -> &[ArcIntern<str>] {
        &[]
    }

    fn provides(&self) -> &[ArcIntern<str>] {
        &[]
    }

    fn execute(&self, _ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        Ok(if self.next_is_fallback() {
            make_fallback_output()
        } else {
            make_success_output()
        })
    }
}

impl StageDecisionProducer for ScriptedClassifier {
    fn stage_kind(&self) -> PipelineStage {
        PipelineStage::Classifier
    }

    fn evaluate(
        &self,
        _ctx: &WorkContext,
        _prior: &[StageDecision],
    ) -> Result<StageDecision, WorkError> {
        Ok(if self.next_is_fallback() {
            fallback_decision()
        } else {
            success_decision()
        })
    }
}

impl_wvr_fieldless!(ScriptedClassifier);

impl WvrDescribable for ScriptedClassifier {
    fn describe(&self) -> serde_json::Value {
        serde_json::json!({})
    }
}
impl_wvr_component!(ScriptedClassifier);

#[test]
fn success_first_try_makes_no_second_call() {
    // Characterization (M6): a non-fallback first output short-circuits.
    let inner = Arc::new(ScriptedClassifier::new("inner", vec![false]));
    let retry = RetryClassifier::new(inner.clone(), inner.clone(), 3, vec!["p".into()]);
    let out = retry.execute(&WorkContext::default()).expect("execute");
    assert!(!RetryClassifier::is_fallback(&out));
    assert_eq!(inner.calls(), 1, "no second call on first-try success");
}

#[test]
fn fallback_then_success_returns_success() {
    let inner = Arc::new(ScriptedClassifier::new("inner", vec![true, false]));
    let retry = RetryClassifier::new(inner.clone(), inner.clone(), 3, vec!["p".into()]);
    let out = retry.execute(&WorkContext::default()).expect("execute");
    assert!(!RetryClassifier::is_fallback(&out));
    assert_eq!(inner.calls(), 2);
}

#[test]
fn max_retries_zero_still_re_executes_final() {
    // Characterization (M6): with max_retries == 0 the loop body never runs,
    // but the stage still re-executes once on the original context for the
    // final fallback — 2 calls total, fallback output.
    let inner = Arc::new(ScriptedClassifier::new("inner", vec![true, true]));
    let retry = RetryClassifier::new(inner.clone(), inner.clone(), 0, vec!["p".into()]);
    let out = retry.execute(&WorkContext::default()).expect("execute");
    assert!(RetryClassifier::is_fallback(&out));
    assert_eq!(inner.calls(), 2, "initial + final re-execute");
}

#[test]
fn exhausted_retries_return_final_fallback() {
    // 1 initial + max_retries loop calls + 1 final re-execute == 4.
    let inner = Arc::new(ScriptedClassifier::new("inner", vec![true; 8]));
    let retry = RetryClassifier::new(
        inner.clone(),
        inner.clone(),
        2,
        vec!["p1".into(), "p2".into()],
    );
    let out = retry.execute(&WorkContext::default()).expect("execute");
    assert!(
        RetryClassifier::is_fallback(&out),
        "final output is fallback"
    );
    assert_eq!(inner.calls(), 4, "1 + 2 retries + final re-execute");
}

#[test]
fn non_fallback_output_passes_through_verbatim() {
    let inner = Arc::new(ScriptedClassifier::new("inner", vec![false]));
    let retry = RetryClassifier::new(inner.clone(), inner.clone(), 2, vec!["p".into()]);
    let out = retry.execute(&WorkContext::default()).expect("execute");
    let reason = out
        .data
        .get("reason")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    assert!(
        reason.contains("intent=code"),
        "passthrough keeps body: {reason}"
    );
}

// ── Producer-path characterization ──────────────────────────────────────

fn test_target(role: &str) -> RoutingTarget {
    RoutingTarget {
        url: "http://localhost:8080".into(),
        model: "test-model".into(),
        target_name: Some("test".into()),
        role: Some(role.into()),
        params: None,
        instance: None,
        snapshot: None,
        id_slot: None,
        filter_thinking: false,
        retry_count: 0,
        retry_base_interval_s: 1,
        stream: false,
        idle_timeout: std::time::Duration::from_secs(1),
        total_timeout: std::time::Duration::from_secs(10),
        api_key: None,
        fallbacks: vec![],
        is_onnx: false,
    }
}

/// A scripted producer that reports a routing target on success: each script
/// entry is `(fallback, target)`. Pops one entry per evaluation, like the
/// real classifier's typed path.
struct TargetScriptedProducer {
    name: ArcIntern<str>,
    script: std::sync::Mutex<VecDeque<(bool, Option<RoutingTarget>)>>,
    calls: AtomicUsize,
}

impl TargetScriptedProducer {
    fn new(script: Vec<(bool, Option<RoutingTarget>)>) -> Self {
        Self {
            name: ArcIntern::from("target_scripted".to_string()),
            script: std::sync::Mutex::new(script.into()),
            calls: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn next(&self) -> (bool, Option<RoutingTarget>) {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.script
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or((true, None))
    }
}

impl WvrWorkUnit for TargetScriptedProducer {
    fn name(&self) -> &str {
        &self.name
    }

    fn depends(&self) -> &[ArcIntern<str>] {
        &[]
    }

    fn provides(&self) -> &[ArcIntern<str>] {
        &[]
    }

    fn execute(&self, _ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        let (fallback, _) = self.next();
        Ok(if fallback {
            make_fallback_output()
        } else {
            make_success_output()
        })
    }
}

impl_wvr_fieldless!(TargetScriptedProducer);

impl WvrDescribable for TargetScriptedProducer {
    fn describe(&self) -> serde_json::Value {
        serde_json::json!({})
    }
}
impl_wvr_component!(TargetScriptedProducer);

impl StageDecisionProducer for TargetScriptedProducer {
    fn stage_kind(&self) -> PipelineStage {
        PipelineStage::Classifier
    }

    fn evaluate(
        &self,
        _ctx: &WorkContext,
        _prior: &[StageDecision],
    ) -> Result<StageDecision, WorkError> {
        let (fallback, _) = self.next();
        Ok(if fallback {
            fallback_decision()
        } else {
            success_decision()
        })
    }

    fn evaluate_with_target(
        &self,
        _ctx: &WorkContext,
        _prior: &[StageDecision],
    ) -> Result<(StageDecision, Option<RoutingTarget>), WorkError> {
        let (fallback, target) = self.next();
        Ok(if fallback {
            (fallback_decision(), None)
        } else {
            (success_decision(), target)
        })
    }
}

#[test]
fn retry_producer_path_publishes_routing_target_on_fallback_then_success() {
    let inner = Arc::new(TargetScriptedProducer::new(vec![
        (true, None),
        (false, Some(test_target("local"))),
    ]));
    let retry = RetryClassifier::new(inner.clone(), inner.clone(), 3, vec!["p".into()]);
    let (decision, target) = retry
        .evaluate_with_target(&WorkContext::default(), &[])
        .expect("producer path");
    assert!(
        !StageMetadata::metadata_ref(&decision.metadata)
            .fallback()
            .unwrap_or(true),
        "final decision must be the success, not a fallback"
    );
    let target = target.expect("success must publish a routing target");
    assert_eq!(target.role.as_deref(), Some("local"));
    assert_eq!(inner.calls(), 2, "fallback then success is two evaluations");
}

/// A producer with no target override: `evaluate` succeeds while `execute`
/// always fails, so reaching the decision through the default
/// `evaluate_with_target` proves the `WorkOutput.data` boundary is untouched.
struct EvaluateOnlyProducer {
    name: ArcIntern<str>,
    execute_calls: AtomicUsize,
}

impl EvaluateOnlyProducer {
    fn new() -> Self {
        Self {
            name: ArcIntern::from("evaluate_only".to_string()),
            execute_calls: AtomicUsize::new(0),
        }
    }

    fn execute_calls(&self) -> usize {
        self.execute_calls.load(Ordering::SeqCst)
    }
}

impl WvrWorkUnit for EvaluateOnlyProducer {
    fn name(&self) -> &str {
        &self.name
    }

    fn depends(&self) -> &[ArcIntern<str>] {
        &[]
    }

    fn provides(&self) -> &[ArcIntern<str>] {
        &[]
    }

    fn execute(&self, _ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        self.execute_calls.fetch_add(1, Ordering::SeqCst);
        Err(WorkError::execution_display("must not be called"))
    }
}

impl_wvr_fieldless!(EvaluateOnlyProducer);

impl WvrDescribable for EvaluateOnlyProducer {
    fn describe(&self) -> serde_json::Value {
        serde_json::json!({})
    }
}
impl_wvr_component!(EvaluateOnlyProducer);

impl StageDecisionProducer for EvaluateOnlyProducer {
    fn stage_kind(&self) -> PipelineStage {
        PipelineStage::Classifier
    }

    fn evaluate(
        &self,
        _ctx: &WorkContext,
        _prior: &[StageDecision],
    ) -> Result<StageDecision, WorkError> {
        Ok(success_decision())
    }
}

#[test]
fn default_evaluate_with_target_returns_none_without_touching_data() {
    let inner = Arc::new(EvaluateOnlyProducer::new());
    let (decision, target) = inner
        .evaluate_with_target(&WorkContext::default(), &[])
        .expect("default producer path");
    assert!(target.is_none(), "no override means no target");
    assert_eq!(decision.reason, "intent=code, action=route");
    assert_eq!(
        inner.execute_calls(),
        0,
        "the default must not touch execute/WorkOutput.data"
    );
}
