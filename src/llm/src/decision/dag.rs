//! Ladder DAG: the sanitize → rule → cache → model → fallback chain as an
//! `ExecutionPlan` plus a plan-driven decide entry point.
//!
//! [`ladder_plan`] builds a five-node linear [`TargetRegistry`](fluent_dag::target::TargetRegistry)
//! (each rung provides the capability the next rung depends on) and resolves
//! the `fallback` seed through the `All` path, so the returned order is the
//! canonical rung order. [`decide_with_ladder_dag`] walks that plan in order,
//! threading a single [`WorkContext`] through [`SanitizeUnit`](crate::decision::SanitizeUnit)
//! and the rule/cache/model/fallback rungs; the model rung calls the caller's
//! factory with the redacted text, so vectors and verdicts match
//! [`decide_with_ladder_sanitized`](crate::decision::decide_with_ladder_sanitized)
//! exactly. A sanitize refusal surfaces as terminal
//! [`Rejected`](crate::decision::DecisionError::Rejected) (same variant, rung-tagged message).

use std::future::Future;

use common_core::interner::CapabilityInterner;
use fluent_dag::resolver::{DependencyResolver, ExecutionPlan};
use fluent_dag::target::{ExecutorKind, Target, TargetRegistry, TargetType};
use fluent_wvr::{ArcIntern, WorkContext, WorkUnit};

use crate::decision::{
    Decision, DecisionBreaker, DecisionCache, DecisionError, DecisionTransport, SanitizeUnit,
};

/// Registry target names (and walk order) for the ladder chain.
pub const LADDER_RUNGS: [&str; 5] = ["sanitize", "rule", "cache", "model", "fallback"];

/// Edge capabilities chaining rung `i` to rung `i + 1`.
const EDGE_CAPS: [&str; 4] = [
    "ladder.sanitized",
    "ladder.ruled",
    "ladder.cached",
    "ladder.modeled",
];

/// Build the five-rung linear registry: rung `i` provides the capability rung
/// `i + 1` depends on, so resolving `fallback` pulls the whole chain in order.
fn ladder_registry(caps: &CapabilityInterner) -> TargetRegistry {
    let mut registry = TargetRegistry::new();
    for (index, name) in LADDER_RUNGS.iter().enumerate() {
        let depends = if index == 0 {
            caps.to_bitvec(&[])
        } else {
            caps.to_bitvec(&[EDGE_CAPS[index - 1]])
        };
        let provides = if index + 1 < LADDER_RUNGS.len() {
            caps.to_bitvec(&[EDGE_CAPS[index]])
        } else {
            caps.to_bitvec(&[])
        };
        registry
            .register(
                Target::new()
                    .id(index as i64)
                    .name(ArcIntern::from(*name))
                    .target_type(TargetType::Phony)
                    .executor(ExecutorKind::Native)
                    .depends(depends)
                    .provides(provides)
                    .build(),
            )
            .expect("ladder rung names are unique");
    }
    registry
}

/// Build the ladder [`ExecutionPlan`]: five rungs in walk order.
///
/// The registry and interner are local; the plan is an owned value (order +
/// names), so no borrow escapes. Resolving the `fallback` seed through the
/// `All` path pulls the closed linear chain in topological order.
///
/// ```rust
/// use fluent_llm::decision::ladder_plan;
///
/// let plan = ladder_plan();
/// assert!(plan.target_names.iter().map(String::as_str).eq(
///     ["sanitize", "rule", "cache", "model", "fallback"]
/// ));
/// assert_eq!(plan.order, vec![0, 1, 2, 3, 4]);
/// ```
pub fn ladder_plan() -> ExecutionPlan {
    let caps = CapabilityInterner::new();
    let registry = ladder_registry(&caps);
    let plan = DependencyResolver::new(&registry)
        .resolve(&["fallback"])
        .expect("ladder chain is closed by construction");
    // Compose without per-entry boilerplate: the helper must agree with the
    // stored names on a fresh registry (stale-index skipping is a no-op here).
    debug_assert_eq!(plan.resolve_names(&registry), plan.target_names);
    plan
}

/// Run the full chain driven by [`ladder_plan`] in plan order.
///
/// A single [`WorkContext`] carries `prompt` into the sanitize rung
/// ([`SanitizeUnit`]) and the `redacted` text out of it into the model rung;
/// rule/cache/fallback behave as in
/// [`decide_with_ladder_sanitized`](crate::decision::decide_with_ladder_sanitized)
/// (`Ok(Some)` wins, `Ok(None)` skips, `Unavailable` continues to the static
/// fallback, only `Rejected` is terminal). The model factory receives the
/// sanitized text, never the raw prompt.
///
/// ```rust
/// use fluent_llm::client::block_on;
/// use fluent_llm::decision::{
///     decide_with_ladder_dag, Decision, DecisionBreaker, DecisionCache, DecisionError,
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
/// let out = block_on(decide_with_ladder_dag(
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
///         Err::<Decision, _>(DecisionError::Unavailable("down".to_string()))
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
pub async fn decide_with_ladder_dag<MF, Fut>(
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
    let plan = ladder_plan();
    let mut ctx = WorkContext::default();
    ctx.set("prompt".to_string(), prompt);
    let sanitize = SanitizeUnit::new(
        transport.clone(),
        base_url.to_string(),
        model_name.to_string(),
    );
    let mut rule = rule;
    let mut model = Some(model);
    let mut fallback = Some(fallback);
    for rung in &plan.target_names {
        match rung.as_str() {
            "sanitize" => {
                let output = sanitize
                    .execute(&ctx)
                    .map_err(|error| DecisionError::Rejected(error.to_string()))?;
                let text: String = output
                    .data_ref()
                    .map_err(|error| DecisionError::Rejected(error.to_string()))?;
                ctx.set("redacted".to_string(), text);
            }
            "rule" => {
                if let Some(hit) = rule.take() {
                    let mut hit = hit;
                    hit.cached = false;
                    return Ok(hit);
                }
            }
            "cache" => {
                if cacheable {
                    if let Some(hit) = cache.get(key.as_str()) {
                        return Ok(hit);
                    }
                }
            }
            "model" => {
                // Tripped breaker short-circuits without sending; the walk
                // continues to the static fallback.
                if breaker.check().is_err() {
                    continue;
                }
                let Some(factory) = model.take() else {
                    continue;
                };
                let Some(redacted) = ctx.get::<String>("redacted").map(|text| (*text).clone())
                else {
                    continue;
                };
                match factory(redacted).await {
                    Ok(decision) => {
                        breaker.record_success();
                        // Degraded successes answer once but never populate
                        // the cache (mirrors `get_or_decide`).
                        if cacheable && !decision.degraded {
                            cache.insert(key.clone(), decision.clone());
                        }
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
            "fallback" => {
                if let Some(hit) = fallback.take() {
                    return Ok(hit);
                }
            }
            _ => {}
        }
    }
    fallback.take().map_or_else(
        || {
            Err(DecisionError::Unavailable(
                "ladder plan exhausted without a decision".to_string(),
            ))
        },
        Ok,
    )
}
