//! Graph-directed ladder: sanitize → rule → cache → model → fallback as a
//! supervised wave plus a plan-ordered walk.
//!
//! Topology stays single-sourced: rung order resolves through
//! [`ladder_plan`](super::dag::ladder_plan) via
//! [`Rung::walk`](super::rungs::Rung::walk), so the rung order cannot drift
//! from the canonical chain. `decide_supervised` runs that
//! order in two phases:
//!
//! 1. **Supervised wave.** The real [`SanitizeUnit`]
//!    plus three value-rung carriers ([`LadderRuleUnit`], [`LadderCacheUnit`],
//!    [`LadderFallbackUnit`]) register as `Arc<dyn WvrComponent>` in a
//!    [`SupervisedBatch`](fluent_concurrency::batch::SupervisedBatch) whose
//!    `depends`/`provides` edges mirror the ladder capabilities, so a
//!    sanitize refusal cancels the dependents through the shared
//!    `DependencyGraph` (genuine containment,
//!    never auto-restart). The prompt seed and the redacted handoff ride the typed [`OutputStore`](fluent_wvr::OutputStore)
//!    channel (`ctx.set::<T>` / `ctx.get::<T>`), never the stringly
//!    `metadata` map.
//! 2. **Ordered dispatch from the wave summary.** Rule-wins-first resolves
//!    by reading the supervised outputs in rung order (rule, then cache) —
//!    the carriers already ran under supervision, so the summary is read,
//!    never re-executed: there is exactly one walker. Then the model rung
//!    runs the caller's factory with the supervised redacted text through
//!    the shared [`ModelRung::send`](super::rungs::ModelRung::send), and the
//!    static fallback closes the walk from the same summary. `Unavailable`
//!    skips to fallback, only `Rejected` is terminal, and degraded
//!    successes answer once but never populate the cache — exactly the
//!    canonical semantics, pinned by the parity tests.
//!
//! The pure render → decode → policy stage is supervised where it applies
//! (it needs a [`QuestionSpec`] and
//! [`ThresholdSet`], which the ladder
//! signature does not carry) by `supervise_pure_pipeline`, using the real
//! [`RenderQuestionUnit`],
//! [`DecodeDecisionUnit`], and
//! [`PolicyVerdictUnit`] units.

use std::future::Future;
use std::sync::{Arc, LazyLock};

use fluent_dag::resolver::ExecutionPlan;
use fluent_wvr::{
    ArcIntern, WorkContext, WorkError, WorkOutput, WvrComponent, WvrDescribable, WvrWorkUnit,
};

use crate::decision::rungs::{
    LadderInputs, ModelRung, PREFIX_WAVE_SIZE, Rung, batch_registration_error, completed_output,
};
use crate::decision::{
    Decision, DecisionBreaker, DecisionCache, DecisionError, DecisionTransport, DecodeDecisionUnit,
    PolicyVerdictUnit, QuestionSpec, RenderQuestionUnit, SanitizeUnit, ThresholdSet, Verdict,
};

/// Typed-channel key carrying the raw prompt into the supervised wave.
const PROMPT_KEY: &str = "prompt";
/// Typed-channel key carrying the redacted text out of the sanitize rung.
const REDACTED_KEY: &str = "redacted";
/// Typed-channel key carrying the rule rung's verdict.
const RULE_KEY: &str = "rule";
/// Typed-channel key carrying the cache rung's hit.
const CACHE_KEY: &str = "cache";
/// Typed-channel key carrying the static fallback decision.
const FALLBACK_KEY: &str = "fallback";

/// Rule rung as a supervised `WvrComponent`: carries the deterministic verdict.
pub struct LadderRuleUnit {
    verdict: Option<Decision>,
}

impl LadderRuleUnit {
    /// Rung name: the batch summary lookups key on this.
    pub const NAME: &str = "ladder.rule";

    /// Carry `verdict` (`None` declines the rung, like the canonical walk).
    #[must_use]
    pub fn new(verdict: Option<Decision>) -> Self {
        Self { verdict }
    }
}

impl WvrWorkUnit for LadderRuleUnit {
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
    fn execute(&self, ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        match &self.verdict {
            Some(hit) => {
                let mut hit = hit.clone();
                hit.cached = false;
                ctx.outputs.set(RULE_KEY, hit);
                Ok(WorkOutput::ok("rule"))
            }
            None => Ok(WorkOutput::fail("ladder.rule declines")),
        }
    }
}

fluent_wvr::impl_wvr_fieldless!(LadderRuleUnit);

impl WvrDescribable for LadderRuleUnit {
    fn describe(&self) -> serde_json::Value {
        fluent_wvr::describe_wvr_work_unit(
            self.name(),
            self.depends(),
            self.provides(),
            Some("pure"),
        )
    }
}

fluent_wvr::impl_wvr_component!(LadderRuleUnit);

/// Cache rung as a supervised `WvrComponent`: carries the pre-wave lookup hit.
pub struct LadderCacheUnit {
    hit: Option<Decision>,
}

impl LadderCacheUnit {
    /// Rung name: the batch summary lookups key on this.
    pub const NAME: &str = "ladder.cache";

    /// Carry `hit` (the `DecisionCache::get` snapshot taken before the
    /// wave, so the unit stays `'static` without borrowing the cache).
    #[must_use]
    pub fn new(hit: Option<Decision>) -> Self {
        Self { hit }
    }
}

impl WvrWorkUnit for LadderCacheUnit {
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
    fn execute(&self, ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        match &self.hit {
            Some(hit) => {
                ctx.outputs.set(CACHE_KEY, hit.clone());
                Ok(WorkOutput::ok("cache"))
            }
            None => Ok(WorkOutput::fail("ladder.cache declines")),
        }
    }
}

fluent_wvr::impl_wvr_fieldless!(LadderCacheUnit);

impl WvrDescribable for LadderCacheUnit {
    fn describe(&self) -> serde_json::Value {
        fluent_wvr::describe_wvr_work_unit(
            self.name(),
            self.depends(),
            self.provides(),
            Some("pure"),
        )
    }
}

fluent_wvr::impl_wvr_component!(LadderCacheUnit);

/// Fallback rung as a supervised `WvrComponent`: carries the static decision.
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

impl WvrWorkUnit for LadderFallbackUnit {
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
    fn execute(&self, ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        ctx.outputs.set(FALLBACK_KEY, self.fallback.clone());
        Ok(WorkOutput::ok("fallback"))
    }
}

fluent_wvr::impl_wvr_fieldless!(LadderFallbackUnit);

impl WvrDescribable for LadderFallbackUnit {
    fn describe(&self) -> serde_json::Value {
        fluent_wvr::describe_wvr_work_unit(
            self.name(),
            self.depends(),
            self.provides(),
            Some("pure"),
        )
    }
}

fluent_wvr::impl_wvr_component!(LadderFallbackUnit);

/// Build the supervised ladder [`ExecutionPlan`]: the canonical five rungs.
///
/// Deprecated: the topology single home is
/// [`ladder_plan`](super::dag::ladder_plan); this alias exists for external
/// callers only. New code uses `ladder_plan` directly.
#[deprecated(note = "use `ladder_plan()`; the supervised plan delegates to it unchanged")]
#[must_use]
pub fn supervised_ladder_plan() -> ExecutionPlan {
    super::dag::ladder_plan()
}

/// Run the full chain: supervised sanitize prefix wave, order-driven
/// summary dispatch, shared model send, supervised fallback tail.
///
/// The sanitize rung executes as the real [`SanitizeUnit`](crate::decision::SanitizeUnit)
/// under [`SupervisedBatch`](fluent_concurrency::batch::SupervisedBatch)
/// supervision; a refusal is terminal [`Rejected`](DecisionError::Rejected)
/// before any other rung runs (the sanitize unit provides
/// `ladder.sanitized`, so the shared `DependencyGraph` cancels the
/// dependents — genuine graph containment). Rule-wins-first resolves by
/// reading the supervised rung outputs in plan order — the carriers
/// already ran under supervision, so the summary is read, never
/// re-executed: exactly one walker. The model rung calls `model` with the
/// supervised redacted text through the shared
/// [`ModelRung::send`](super::rungs::ModelRung::send) (canonical breaker
/// and cache semantics: a tripped breaker skips the send, `Unavailable`
/// continues to the static fallback, `Rejected`/`Decode` are terminal, and
/// degraded successes answer once but never populate the cache), and the
/// static fallback closes the walk from the same summary.
pub(crate) async fn decide_supervised<MF, Fut>(
    inputs: LadderInputs<'_>,
    model: MF,
) -> Result<Decision, DecisionError>
where
    MF: FnOnce(String) -> Fut + Send,
    Fut: Future<Output = Result<Decision, DecisionError>> + Send,
{
    let LadderInputs {
        rule,
        cache,
        key,
        cacheable,
        breaker,
        transport,
        base_url,
        model_name,
        prompt,
        fallback,
    } = inputs;
    let plan = super::dag::ladder_plan();
    // Phase gating rides `ExecutionPlan::order`: the prefix wave covers the
    // sync prefix, the model send runs at the model position, the tail
    // reads the fallback rung. Any rung reorder must go through
    // `decision::dag::ladder_plan` (single home for the chain topology).
    debug_assert!(
        Rung::walk(&plan).eq([
            Rung::Sanitize,
            Rung::Rule,
            Rung::Cache,
            Rung::Model,
            Rung::Fallback
        ]),
        "supervised ladder walk order drifted from ExecutionPlan",
    );

    // Phase 1a — sanitize gate wave: the real sanitize unit runs alone
    // first. A refused remote send returns here, before any cache lookup
    // can touch cache LRU state and before any carrier spawns.
    let rt = fluent_concurrency::tokio_runtime();
    let caps = fluent_wvr::CapabilitySet::new();
    let shared = fluent_wvr::OutputStore::default();
    let mut sanitize_ctx = WorkContext::for_unit_in_batch(&rt, &caps, |_| {});
    sanitize_ctx.outputs = shared.clone();
    sanitize_ctx.set(PROMPT_KEY, prompt);
    let sanitize: Arc<dyn WvrComponent> = Arc::new(SanitizeUnit::new(
        transport.clone(),
        base_url.to_string(),
        model_name.to_string(),
    ));
    let mut gate = fluent_concurrency::batch::SupervisedBatch::new(Arc::clone(&rt), caps.clone());
    gate.register_with_context(Arc::clone(&sanitize), sanitize_ctx)
        .map_err(|error| batch_registration_error(&error))?;
    let gate_summary = (&mut gate).await;
    let gate_settled = gate_summary.completed.len()
        + gate_summary.failed.len()
        + gate_summary.cancelled.len()
        + gate_summary.panicked.len();
    debug_assert_eq!(gate_settled, 1, "sanitize gate wave settles its one unit");

    // Sanitize refusal is terminal: the walk never reaches rule, cache,
    // model, or fallback (mirrors the canonical sanitize gate).
    let Some(sanitize_out) = completed_output(&gate_summary, "decision.sanitize") else {
        let detail = gate_summary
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
    if !sanitize_out.is_accept() {
        return Err(DecisionError::Rejected(
            "supervised sanitize rung declined".to_string(),
        ));
    }
    let redacted: std::sync::Arc<String> =
        shared.get::<String>(REDACTED_KEY).ok_or_else(|| {
            DecisionError::Rejected(
                "supervised sanitize rung emitted no redacted text".to_string(),
            )
        })?;

    // The cache lookup runs only after the gate passes: the carrier then
    // holds exactly what the canonical cache rung would have seen, and a
    // refused send never warms the cache. A rule hit never reads the
    // cache: the rule rung precedes it and wins first, so no model future
    // is constructed and no cache probe warms an unvisited rung.
    let cache_hit = if cacheable && rule.is_none() {
        cache.get(key.as_str())
    } else {
        None
    };

    // Phase 1b — value carriers as graph nodes. Each carrier writes its
    // verdict into the shared typed store; the success markers in the
    // summary only record accept/decline, never JSON payloads.
    let mut batch = fluent_concurrency::batch::SupervisedBatch::new(Arc::clone(&rt), caps.clone());
    let carrier_ctx = || {
        let mut ctx = WorkContext::for_unit_in_batch(&rt, &caps, |_| {});
        ctx.outputs = shared.clone();
        ctx
    };
    let rule_unit: Arc<dyn WvrComponent> = Arc::new(LadderRuleUnit::new(rule));
    let cache_unit: Arc<dyn WvrComponent> = Arc::new(LadderCacheUnit::new(cache_hit));
    let fallback_unit: Arc<dyn WvrComponent> = Arc::new(LadderFallbackUnit::new(fallback));
    batch
        .register_with_context(Arc::clone(&rule_unit), carrier_ctx())
        .map_err(|error| batch_registration_error(&error))?
        .register_with_context(Arc::clone(&cache_unit), carrier_ctx())
        .map_err(|error| batch_registration_error(&error))?
        .register_with_context(Arc::clone(&fallback_unit), carrier_ctx())
        .map_err(|error| batch_registration_error(&error))?;
    let summary = (&mut batch).await;
    let settled = summary.completed.len()
        + summary.failed.len()
        + summary.cancelled.len()
        + summary.panicked.len();
    debug_assert_eq!(
        settled + gate_settled,
        PREFIX_WAVE_SIZE,
        "both waves must settle exactly their registered carriers",
    );

    // Phase 2 — order-driven dispatch over the supervised summary, then the
    // shared model send at the model position. Rule/cache winners are read
    // from the shared typed store in rung order (never re-executed, never
    // deserialized); the model rung sends the supervised redacted text,
    // never the raw prompt.
    let model_rung = ModelRung {
        cache,
        key: key.as_str(),
        cacheable,
        breaker,
    };
    let mut model = Some(model);
    for rung in Rung::walk(&plan) {
        match rung {
            Rung::Sanitize => {}
            Rung::Rule => {
                // Declined rungs complete with a failure verdict (`success
                // == false`), not an error: only accepted outputs win, and
                // declines fall through to the next rung in plan order.
                // The verdict itself travels through the shared typed
                // store, never a JSON round-trip.
                if completed_output(&summary, LadderRuleUnit::NAME)
                    .is_some_and(fluent_wvr::WorkOutput::is_accept)
                {
                    let hit: Decision = shared
                        .get::<Decision>(RULE_KEY)
                        .map(|arc| (*arc).clone())
                        .ok_or_else(|| {
                            DecisionError::Decode(
                                "supervised rule rung emitted no decision".to_string(),
                            )
                        })?;
                    return Ok(hit);
                }
            }
            Rung::Cache => {
                if completed_output(&summary, LadderCacheUnit::NAME)
                    .is_some_and(fluent_wvr::WorkOutput::is_accept)
                {
                    let hit: Decision = shared
                        .get::<Decision>(CACHE_KEY)
                        .map(|arc| (*arc).clone())
                        .ok_or_else(|| {
                            DecisionError::Decode(
                                "supervised cache rung emitted no decision".to_string(),
                            )
                        })?;
                    return Ok(hit);
                }
            }
            Rung::Model => {
                let Some(factory) = model.take() else {
                    continue;
                };
                let text: String = (*redacted).clone();
                match model_rung.send(factory, text).await {
                    Ok(decision) => {
                        return Ok(decision);
                    }
                    Err(error) => {
                        if super::rungs::is_terminal_error(&error) {
                            return Err(error);
                        }
                        // `Unavailable` (including a tripped breaker) falls
                        // through to the fallback rung below.
                    }
                }
            }
            Rung::Fallback => {
                // Static fallback from the supervised wave (always accepts,
                // so its absence here means the plan exhausted — the dag
                // tail signal).
                let Some(_fallback_out) =
                    completed_output(&summary, LadderFallbackUnit::NAME)
                else {
                    return Err(DecisionError::Unavailable(
                        "ladder plan exhausted without a decision".to_string(),
                    ));
                };
                let ordered: Decision = shared
                    .get::<Decision>(FALLBACK_KEY)
                    .map(|arc| (*arc).clone())
                    .ok_or_else(|| {
                        DecisionError::Decode(
                            "supervised fallback rung emitted no decision".to_string(),
                        )
                    })?;
                return Ok(ordered);
            }
        }
    }
    // Unreachable for the canonical plan (the fallback rung always
    // accepts), but the walk is total over any plan shape: exhaustion
    // without a decision is `Unavailable`, never a panic.
    Err(DecisionError::Unavailable(
        "ladder plan exhausted without a decision".to_string(),
    ))
}

/// Run the full chain through the supervised phased waves.
///
/// Prefer [`decide`](super::ladder::decide) with
/// [`Supervision::Supervised`](super::rungs::Supervision); this shim keeps
/// the historical signature compiling for external callers.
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
#[deprecated(note = "use `decide()` with `Supervision::Supervised`")]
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
    decide_supervised(
        LadderInputs {
            rule,
            cache,
            key,
            cacheable,
            breaker,
            transport,
            base_url,
            model_name,
            prompt,
            fallback,
        },
        model,
    )
    .await
}

/// Outcome of the supervised pure pipeline: the rendered prompt, the
/// decoded decision, and its policy verdict.
#[derive(Debug, Clone, PartialEq)]
pub struct SupervisedPureOutcome {
    /// Prompt rendered by [`RenderQuestionUnit`].
    pub prompt: String,
    /// Decision decoded by [`DecodeDecisionUnit`].
    pub decision: Decision,
    /// Verdict read by [`PolicyVerdictUnit`].
    pub verdict: Verdict,
}

/// Supervise the pure render → decode → policy stage with real units.
///
/// The offline pure-scoring entry (kept: scored-log analysis with no live
/// model; no in-repo callers yet, so no removal without a consumer).
/// Wave one runs [`RenderQuestionUnit`]
/// and [`DecodeDecisionUnit`] under a
/// [`SupervisedBatch`](fluent_concurrency::batch::SupervisedBatch) with
/// typed seeds (`state`/`question` strings, the `raw_response` JSON value);
/// the pair shares no typed channel (decode carries its own candidates),
/// so concurrent wave-1 execution is sound. Wave two runs
/// [`PolicyVerdictUnit`]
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
