//! Graph-directed ladder: sanitize → rule → cache → model → fallback as a
//! supervised wave plus a plan-ordered walk.
//!
//! Topology stays single-sourced: [`supervised_ladder_plan`] delegates to
//! [`ladder_plan`](super::dag::ladder_plan), so the rung order cannot drift
//! from the canonical chain. [`decide_with_supervised_ladder`] runs that
//! order in two phases:
//!
//! 1. **Supervised wave.** The real [`SanitizeUnit`](crate::decision::SanitizeUnit)
//!    plus three value-rung carriers ([`LadderRuleUnit`], [`LadderCacheUnit`],
//!    [`LadderFallbackUnit`]) register as `Arc<dyn Component>` in a
//!    [`SupervisedBatch`](fluent_concurrency::batch::SupervisedBatch) whose
//!    `depends`/`provides` edges mirror the ladder capabilities, so a
//!    sanitize refusal cancels the dependents through the shared
//!    `DependencyGraph` (containment-only, never auto-restart). The prompt
//!    seed and the redacted handoff ride the typed [`OutputStore`](fluent_wvr::OutputStore)
//!    channel (`ctx.set::<T>` / `ctx.get::<T>`), never the stringly
//!    `metadata` map.
//! 2. **Ordered dispatch.** Rule-wins-first resolves through a
//!    [`ComponentCascade`](fluent_wvr::wrapper::ComponentCascade) over the sync
//!    prefix (first-accepted-wins, the sync twin of the canonical
//!    `first_accept_in_order` walk — no second walker), then the model rung
//!    runs the caller's factory with the supervised redacted text and the
//!    static fallback closes the walk. `Unavailable` skips to fallback,
//!    only `Rejected` is terminal, and degraded successes answer once but
//!    never populate the cache — exactly the canonical semantics, pinned by
//!    the parity tests.
//!
//! The pure render → decode → policy stage is supervised where it applies
//! (it needs a [`QuestionSpec`](crate::decision::QuestionSpec) and
//! [`ThresholdSet`](crate::decision::ThresholdSet), which the ladder
//! signature does not carry) by [`supervise_pure_pipeline`], using the real
//! [`RenderQuestionUnit`](crate::decision::RenderQuestionUnit),
//! [`DecodeDecisionUnit`](crate::decision::DecodeDecisionUnit), and
//! [`PolicyVerdictUnit`](crate::decision::PolicyVerdictUnit) units.

use std::future::Future;
use std::sync::{Arc, LazyLock};

use fluent_dag::resolver::ExecutionPlan;
use fluent_wvr::wrapper::ComponentCascade;
use fluent_wvr::{ArcIntern, Component, Describable, WorkContext, WorkError, WorkOutput, WorkUnit};

use crate::decision::{
    Decision, DecisionBreaker, DecisionCache, DecisionError, DecisionTransport, DecodeDecisionUnit,
    PolicyVerdictUnit, QuestionSpec, RenderQuestionUnit, SanitizeUnit, ThresholdSet, Verdict,
};

/// Typed-channel key carrying the raw prompt into the supervised wave.
const PROMPT_KEY: &str = "prompt";
/// Typed-channel key carrying the redacted text out of the sanitize rung.
const REDACTED_KEY: &str = "redacted";
/// Typed-channel key recording the winning decision.
const DECISION_KEY: &str = "decision";

/// Map a batch-registration refusal (unreachable: rung names are distinct)
/// into the decision domain without panicking.
fn batch_registration_error(
    error: &fluent_concurrency::batch::SupervisedBatchError,
) -> DecisionError {
    DecisionError::Unavailable(format!("supervised ladder wave refused rung: {error}"))
}

/// Find one completed unit output in a batch summary by rung name.
fn completed_output<'a>(
    summary: &'a fluent_concurrency::batch::SupervisedBatchSummary,
    name: &str,
) -> Option<&'a WorkOutput> {
    summary.completed.iter().find_map(|event| match event {
        fluent_concurrency::batch::SupervisedBatchEvent::Completed {
            name: event_name,
            output,
        } => {
            let event_name: &str = event_name;
            (event_name == name).then_some(output)
        }
        _ => None,
    })
}

/// Rule rung as a supervised `Component`: carries the deterministic verdict.
pub struct LadderRuleUnit {
    verdict: Option<Decision>,
}

impl LadderRuleUnit {
    /// Rung name: the batch summary and cascade lookups key on this.
    pub const NAME: &str = "ladder.rule";

    /// Carry `verdict` (`None` declines the rung, like the canonical walk).
    #[must_use]
    pub fn new(verdict: Option<Decision>) -> Self {
        Self { verdict }
    }
}

impl WorkUnit for LadderRuleUnit {
    fn name(&self) -> &str {
        Self::NAME
    }
    fn depends(&self) -> &[ArcIntern<str>] {
        static DEPS: LazyLock<[ArcIntern<str>; 1]> =
            LazyLock::new(|| [ArcIntern::from("ladder.sanitized")]);
        &*DEPS
    }
    fn provides(&self) -> &[ArcIntern<str>] {
        static PROVIDES: LazyLock<[ArcIntern<str>; 1]> =
            LazyLock::new(|| [ArcIntern::from("ladder.ruled")]);
        &*PROVIDES
    }
    fn execute(&self, _ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        match &self.verdict {
            Some(hit) => {
                let mut hit = hit.clone();
                hit.cached = false;
                WorkOutput::typed("rule", &hit)
            }
            None => Ok(WorkOutput::fail("ladder.rule declines")),
        }
    }
}

fluent_wvr::impl_fieldless!(LadderRuleUnit);

impl Describable for LadderRuleUnit {
    fn describe(&self) -> serde_json::Value {
        fluent_wvr::describe_work_unit(self.name(), self.depends(), self.provides(), Some("pure"))
    }
}

fluent_wvr::impl_component!(LadderRuleUnit);

/// Cache rung as a supervised `Component`: carries the pre-wave lookup hit.
pub struct LadderCacheUnit {
    hit: Option<Decision>,
}

impl LadderCacheUnit {
    /// Rung name: the batch summary and cascade lookups key on this.
    pub const NAME: &str = "ladder.cache";

    /// Carry `hit` (the `DecisionCache::get` snapshot taken before the
    /// wave, so the unit stays `'static` without borrowing the cache).
    #[must_use]
    pub fn new(hit: Option<Decision>) -> Self {
        Self { hit }
    }
}

impl WorkUnit for LadderCacheUnit {
    fn name(&self) -> &str {
        Self::NAME
    }
    fn depends(&self) -> &[ArcIntern<str>] {
        static DEPS: LazyLock<[ArcIntern<str>; 1]> =
            LazyLock::new(|| [ArcIntern::from("ladder.ruled")]);
        &*DEPS
    }
    fn provides(&self) -> &[ArcIntern<str>] {
        static PROVIDES: LazyLock<[ArcIntern<str>; 1]> =
            LazyLock::new(|| [ArcIntern::from("ladder.cached")]);
        &*PROVIDES
    }
    fn execute(&self, _ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        match &self.hit {
            Some(hit) => WorkOutput::typed("cache", hit),
            None => Ok(WorkOutput::fail("ladder.cache declines")),
        }
    }
}

fluent_wvr::impl_fieldless!(LadderCacheUnit);

impl Describable for LadderCacheUnit {
    fn describe(&self) -> serde_json::Value {
        fluent_wvr::describe_work_unit(self.name(), self.depends(), self.provides(), Some("pure"))
    }
}

fluent_wvr::impl_component!(LadderCacheUnit);

/// Fallback rung as a supervised `Component`: carries the static decision.
pub struct LadderFallbackUnit {
    fallback: Decision,
}

impl LadderFallbackUnit {
    /// Rung name: the batch summary lookup keys on this.
    pub const NAME: &str = "ladder.fallback";

    /// Carry the static `fallback` (the rung always accepts).
    #[must_use]
    pub fn new(fallback: Decision) -> Self {
        Self { fallback }
    }
}

impl WorkUnit for LadderFallbackUnit {
    fn name(&self) -> &str {
        Self::NAME
    }
    fn depends(&self) -> &[ArcIntern<str>] {
        static DEPS: LazyLock<[ArcIntern<str>; 1]> =
            LazyLock::new(|| [ArcIntern::from("ladder.cached")]);
        &*DEPS
    }
    fn provides(&self) -> &[ArcIntern<str>] {
        &[]
    }
    fn execute(&self, _ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        WorkOutput::typed("fallback", &self.fallback)
    }
}

fluent_wvr::impl_fieldless!(LadderFallbackUnit);

impl Describable for LadderFallbackUnit {
    fn describe(&self) -> serde_json::Value {
        fluent_wvr::describe_work_unit(self.name(), self.depends(), self.provides(), Some("pure"))
    }
}

fluent_wvr::impl_component!(LadderFallbackUnit);

/// Build the supervised ladder [`ExecutionPlan`]: the canonical five rungs.
///
/// The topology has one home — this delegates to
/// [`ladder_plan`](super::dag::ladder_plan), so any rung reorder must go
/// through `decision::dag` (verified by the debug assertion in
/// [`decide_with_supervised_ladder`] and pinned by test).
///
/// ```rust
/// use fluent_llm::decision::{ladder_plan, supervised_ladder_plan};
///
/// let supervised = supervised_ladder_plan();
/// let canonical = ladder_plan();
/// assert_eq!(supervised.target_names, canonical.target_names);
/// assert_eq!(supervised.order, canonical.order);
/// ```
#[must_use]
pub fn supervised_ladder_plan() -> ExecutionPlan {
    super::dag::ladder_plan()
}

/// Run the full chain: supervised sanitize wave, cascade sync-prefix
/// dispatch, model send, static fallback.
///
/// The sanitize rung executes as the real [`SanitizeUnit`](crate::decision::SanitizeUnit)
/// under [`SupervisedBatch`](fluent_concurrency::batch::SupervisedBatch)
/// supervision; a refusal is terminal [`Rejected`](DecisionError::Rejected)
/// before any other rung runs. Rule-wins-first over the sync prefix
/// resolves through [`ComponentCascade`](fluent_wvr::wrapper::ComponentCascade)
/// (first-accepted-wins over the supervised rung handles, which are pure
/// value carriers, so re-resolution is idempotent). The model rung calls
/// `model` with the supervised redacted text with canonical breaker and
/// cache semantics: a tripped breaker skips the send, `Unavailable`
/// continues to the static fallback, `Rejected`/`Decode` are terminal, and
/// degraded successes answer once but never populate the cache.
///
/// ```rust
/// use fluent_llm::client::block_on;
/// use fluent_llm::decision::{
///     decide_with_supervised_ladder, Decision, DecisionBreaker, DecisionCache,
///     DecisionTransport,
/// };
///
/// let rule = Decision::from_distribution(
///     "RULE",
///     vec![("RULE".to_string(), 1.0)],
///     "m".to_string(),
///     1,
///     0,
///     false,
/// )
/// .expect("rule");
/// let out = block_on(decide_with_supervised_ladder(
///     Some(rule),
///     &DecisionCache::try_new(4).expect("cache"),
///     "k".to_string(),
///     true,
///     &DecisionBreaker::new(3, 60_000).expect("breaker"),
///     &DecisionTransport::local_only(),
///     "http://127.0.0.1:8080",
///     "m",
///     "hello".to_string(),
///     |redacted| async move {
///         assert_eq!(redacted, "hello");
///         Err::<Decision, _>(fluent_llm::decision::DecisionError::Unavailable("down".to_string()))
///     },
///     Decision::from_distribution(
///         "FALLBACK",
///         vec![("FALLBACK".to_string(), 1.0)],
///         "m".to_string(),
///         1,
///         0,
///         false,
///     )
///     .expect("fallback"),
/// ))
/// .expect("ladder");
/// assert_eq!(out.label, "RULE");
/// ```
#[allow(clippy::too_many_arguments)]
pub async fn decide_with_supervised_ladder<MF, Fut>(
    rule: Option<Decision>,
    cache: &DecisionCache,
    key: String,
    cacheable: bool,
    breaker: &DecisionBreaker,
    transport: &DecisionTransport,
    base_url: &str,
    model_name: &str,
    prompt: String,
    model: MF,
    fallback: Decision,
) -> Result<Decision, DecisionError>
where
    MF: FnOnce(String) -> Fut + Send,
    Fut: Future<Output = Result<Decision, DecisionError>> + Send,
{
    let plan = supervised_ladder_plan();
    // The walk order rides the DAG plan: any rung reorder must go through
    // `decision::dag::ladder_plan` (single home for the chain topology).
    debug_assert!(
        plan.target_names
            .iter()
            .map(String::as_str)
            .eq(["sanitize", "rule", "cache", "model", "fallback"]),
        "supervised ladder walk order drifted from ExecutionPlan",
    );

    // The cache lookup is sync, so snapshot it before the wave: the carrier
    // then holds exactly what the canonical cache rung would have seen.
    let cache_hit = if cacheable {
        cache.get(key.as_str())
    } else {
        None
    };

    // One typed accumulator threads the decision; the prompt seed and the
    // redacted handoff below travel as typed `String`s, the winner as a
    // typed `Decision` — never through the stringly metadata map.
    let mut ladder_ctx = WorkContext::default();
    ladder_ctx.set(PROMPT_KEY, prompt);

    // Supervised wave: the real sanitize unit plus the value-rung carriers
    // as graph nodes. The sanitize unit reads its typed `prompt` seed from
    // its own context (seeded here from the typed accumulator).
    let rt = fluent_concurrency::tokio_runtime();
    let caps = fluent_wvr::CapabilitySet::new();
    let mut batch = fluent_concurrency::batch::SupervisedBatch::new(Arc::clone(&rt), caps.clone());
    let mut sanitize_ctx = WorkContext::for_unit_in_batch(&rt, &caps, |_| {});
    if let Some(seed) = ladder_ctx.get::<String>(PROMPT_KEY) {
        sanitize_ctx.set(PROMPT_KEY, (*seed).clone());
    }
    let sanitize: Arc<dyn Component> = Arc::new(SanitizeUnit::new(
        transport.clone(),
        base_url.to_string(),
        model_name.to_string(),
    ));
    let rule_unit: Arc<dyn Component> = Arc::new(LadderRuleUnit::new(rule));
    let cache_unit: Arc<dyn Component> = Arc::new(LadderCacheUnit::new(cache_hit));
    let fallback_unit: Arc<dyn Component> = Arc::new(LadderFallbackUnit::new(fallback));
    batch
        .register_with_context(Arc::clone(&sanitize), sanitize_ctx)
        .map_err(|error| batch_registration_error(&error))?
        .register(Arc::clone(&rule_unit))
        .map_err(|error| batch_registration_error(&error))?
        .register(Arc::clone(&cache_unit))
        .map_err(|error| batch_registration_error(&error))?
        .register(Arc::clone(&fallback_unit))
        .map_err(|error| batch_registration_error(&error))?;
    let summary = (&mut batch).await;

    // Sanitize refusal is terminal: the walk never reaches rule, cache,
    // model, or fallback (mirrors the canonical sanitize gate).
    let Some(sanitize_out) = completed_output(&summary, "decision.sanitize") else {
        let detail = summary
            .failed
            .iter()
            .find_map(|event| match event {
                fluent_concurrency::batch::SupervisedBatchEvent::Failed { name, error } => {
                    let name: &str = name;
                    (name == "decision.sanitize").then(|| error.to_string())
                }
                _ => None,
            })
            .unwrap_or_else(|| "supervised sanitize rung produced no verdict".to_string());
        return Err(DecisionError::Rejected(format!(
            "supervised sanitize rung refused: {detail}"
        )));
    };
    let redacted: String = sanitize_out.data_ref().map_err(|error: WorkError| {
        DecisionError::Rejected(format!(
            "supervised sanitize rung emitted untyped redacted text: {error}"
        ))
    })?;
    ladder_ctx.set(REDACTED_KEY, redacted);

    // Sync-prefix dispatch: first-accepted-wins over the supervised rung
    // handles in rung order. The carriers are pure value rungs, so this
    // re-resolution agrees with the supervised wave by construction.
    let dispatch =
        ComponentCascade::with_units(vec![Arc::clone(&rule_unit), Arc::clone(&cache_unit)]);
    let dispatch_ctx = WorkContext::default();
    let prefix_win: Option<Decision> = match dispatch.execute_first_ok(&dispatch_ctx) {
        Ok(output) if output.is_accept() => {
            Some(output.data_take().map_err(|error: WorkError| {
                DecisionError::Decode(format!(
                    "supervised rule/cache rung emitted an untyped decision: {error}"
                ))
            })?)
        }
        // Both rungs declined (failure verdicts, never errors): the model
        // rung runs next. Value rungs have no error path, so a cascade
        // error here can only mean a supervising bug, not a verdict —
        // falling through to the model keeps the ladder total.
        Ok(_) | Err(_) => None,
    };
    if let Some(hit) = prefix_win {
        ladder_ctx.set(DECISION_KEY, hit.clone());
        return Ok(hit);
    }

    // Model rung: sends the supervised redacted text, never the raw prompt.
    if breaker.check().is_ok() {
        if let Some(text) = ladder_ctx
            .get::<String>(REDACTED_KEY)
            .map(|arc| (*arc).clone())
        {
            match model(text).await {
                Ok(decision) => {
                    breaker.record_success();
                    // Degraded successes answer once but never populate the
                    // cache (mirrors `get_or_decide`).
                    if cacheable && !decision.degraded {
                        cache.insert(key, decision.clone());
                    }
                    ladder_ctx.set(DECISION_KEY, decision.clone());
                    return Ok(decision);
                }
                Err(DecisionError::Unavailable(_)) => {
                    breaker.record_transport_failure();
                }
                Err(DecisionError::Rejected(detail)) => {
                    breaker.record_permanent();
                    return Err(DecisionError::Rejected(detail));
                }
                Err(DecisionError::Decode(detail)) => {
                    breaker.record_permanent();
                    return Err(DecisionError::Decode(detail));
                }
            }
        }
    }

    // Static fallback from the supervised wave (always accepts, so its
    // absence here means the plan exhausted — the dag tail signal).
    let Some(fallback_out) = completed_output(&summary, LadderFallbackUnit::NAME) else {
        return Err(DecisionError::Unavailable(
            "ladder plan exhausted without a decision".to_string(),
        ));
    };
    let ordered: Decision = fallback_out.data_ref().map_err(|error: WorkError| {
        DecisionError::Decode(format!(
            "supervised fallback rung emitted an untyped decision: {error}"
        ))
    })?;
    ladder_ctx.set(DECISION_KEY, ordered.clone());
    Ok(ordered)
}

/// Outcome of the supervised pure pipeline: the rendered prompt, the
/// decoded decision, and its policy verdict.
#[derive(Debug, Clone, PartialEq)]
pub struct SupervisedPureOutcome {
    /// Prompt rendered by [`RenderQuestionUnit`](crate::decision::RenderQuestionUnit).
    pub prompt: String,
    /// Decision decoded by [`DecodeDecisionUnit`](crate::decision::DecodeDecisionUnit).
    pub decision: Decision,
    /// Verdict read by [`PolicyVerdictUnit`](crate::decision::PolicyVerdictUnit).
    pub verdict: Verdict,
}

/// Supervise the pure render → decode → policy stage with real units.
///
/// Wave one runs [`RenderQuestionUnit`](crate::decision::RenderQuestionUnit)
/// and [`DecodeDecisionUnit`](crate::decision::DecodeDecisionUnit) under a
/// [`SupervisedBatch`](fluent_concurrency::batch::SupervisedBatch) with
/// typed seeds (`state`/`question` strings, the `raw_response` JSON value);
/// wave two runs [`PolicyVerdictUnit`](crate::decision::PolicyVerdictUnit)
/// over the supervised decision. Every handoff uses the typed
/// [`OutputStore`](fluent_wvr::OutputStore) channel. A rung that produces
/// no verdict surfaces as [`Dependency`](WorkError::Dependency) (its
/// prerequisite was not satisfied), never a silent default.
pub async fn supervise_pure_pipeline(
    spec: QuestionSpec,
    state: String,
    question: String,
    candidates: Vec<String>,
    model_name: String,
    version: u64,
    thresholds: ThresholdSet,
    raw_response: serde_json::Value,
) -> Result<SupervisedPureOutcome, WorkError> {
    let rt = fluent_concurrency::tokio_runtime();
    let caps = fluent_wvr::CapabilitySet::new();
    let mut wave = fluent_concurrency::batch::SupervisedBatch::new(Arc::clone(&rt), caps.clone());
    let mut render_ctx = WorkContext::for_unit_in_batch(&rt, &caps, |_| {});
    render_ctx.set("state", state);
    render_ctx.set("question", question);
    let mut decode_ctx = WorkContext::for_unit_in_batch(&rt, &caps, |_| {});
    decode_ctx.set("raw_response", raw_response);
    wave.register_with_context(Arc::new(RenderQuestionUnit::new(spec)), render_ctx)
        .map_err(WorkError::execution_display)?
        .register_with_context(
            Arc::new(DecodeDecisionUnit::new(candidates, model_name, version)),
            decode_ctx,
        )
        .map_err(WorkError::execution_display)?;
    let summary = (&mut wave).await;
    let prompt: String = completed_output(&summary, "decision.render")
        .ok_or_else(|| {
            WorkError::Dependency("supervised render rung produced no prompt".to_string())
        })?
        .data_ref()?;
    let decision: Decision = completed_output(&summary, "decision.decode")
        .ok_or_else(|| {
            WorkError::Dependency("supervised decode rung produced no decision".to_string())
        })?
        .data_ref()?;

    let mut second = fluent_concurrency::batch::SupervisedBatch::new(Arc::clone(&rt), caps.clone());
    let mut policy_ctx = WorkContext::for_unit_in_batch(&rt, &caps, |_| {});
    policy_ctx.set("decision", decision.clone());
    second
        .register_with_context(Arc::new(PolicyVerdictUnit::new(thresholds)), policy_ctx)
        .map_err(WorkError::execution_display)?;
    let summary = (&mut second).await;
    let verdict: Verdict = completed_output(&summary, "decision.policy")
        .ok_or_else(|| {
            WorkError::Dependency("supervised policy rung produced no verdict".to_string())
        })?
        .data_ref()?;

    Ok(SupervisedPureOutcome {
        prompt,
        decision,
        verdict,
    })
}

#[cfg(test)]
#[path = "../../tests/supervised_ladder.rs"]
mod supervised_ladder_tests;
