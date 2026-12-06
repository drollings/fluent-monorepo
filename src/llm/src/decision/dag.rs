//! Ladder DAG: the sanitize → rule → cache → model → fallback chain as an
//! `ExecutionPlan` plus a plan-driven decide entry point.
//!
//! Composition: this plan owns the rung *order* (single topology home;
//! `Rung::walk` reads it, pinned by the walker golden); *execution*
//! belongs to `SupervisedBatch` (supervised wave over unit edges) and
//! `first_accept_in_order` (unsupervised walk). No second graph lives
//! here or in `guidance::read::navigator` (straight-line rank-only
//! code documents its stage order instead of minting plan types).
//!
//! [`ladder_plan`] builds a five-node linear [`TargetRegistry`]
//! (each rung provides the capability the next rung depends on) and resolves
//! the `fallback` seed through the `All` path, so the returned order is the
//! canonical rung order. [`decide`](crate::decision::decide) walks that plan
//! in [`ExecutionPlan::order`](fluent_dag::resolver::ExecutionPlan::order)
//! through the rung table in [`crate::decision::rungs`]: the sanitize rung
//! threads a single `WorkContext` through
//! [`SanitizeUnit`](crate::decision::SanitizeUnit), the model rung calls the
//! caller's factory with the redacted text, and a sanitize refusal surfaces
//! as terminal [`Rejected`](crate::decision::DecisionError::Rejected)
//! (same variant, rung-tagged message).

use std::future::Future;

use common_core::interner::CapabilityInterner;
use fluent_dag::resolver::{DependencyResolver, ExecutionPlan};
use fluent_dag::target::{ExecutorKind, Target, TargetRegistry, TargetType};
use fluent_wvr::ArcIntern;

use crate::decision::{Decision, DecisionBreaker, DecisionCache, DecisionError, DecisionTransport};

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
/// The topology is static: the first call builds once via
/// `OnceLock` and every call clones the cached plan, instead of
/// rebuilding the same registry/resolver per judgment. The public
/// owned-plan view is unchanged.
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
    static PLAN: std::sync::OnceLock<ExecutionPlan> = std::sync::OnceLock::new();
    PLAN.get_or_init(|| {
        let caps = CapabilityInterner::new();
        let registry = ladder_registry(&caps);
        let plan = DependencyResolver::new(&registry)
            .resolve(&["fallback"])
            .expect("ladder chain is closed by construction");
        // Compose without per-entry boilerplate: the helper must agree with the
        // stored names on a fresh registry (stale-index skipping is a no-op here).
        debug_assert_eq!(plan.resolve_names(&registry), plan.target_names);
        plan
    })
    .clone()
}

/// Run the full chain driven by [`ladder_plan`] in plan order.
///
/// Prefer [`decide`](super::ladder::decide) with
/// [`Supervision::Unsupervised`](super::rungs::Supervision); this shim keeps
/// the historical signature compiling for external callers.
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
#[deprecated(note = "use `decide()` with `Supervision::Unsupervised`")]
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
    super::ladder::decide(
        super::rungs::LadderInputs {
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
        super::rungs::Supervision::Unsupervised,
        model,
    )
    .await
}
