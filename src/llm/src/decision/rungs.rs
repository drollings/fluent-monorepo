//! Single rung table for the ladder: topology vocabulary + shared behaviors.
//!
//! `ladder_plan` ([`crate::decision::dag::ladder_plan`]) owns the chain
//! topology; this module owns the rung vocabulary ([`Rung`]) and the rung
//! behaviors both drivers share. The unsupervised driver
//! ([`crate::decision::decide`], `Supervision::Unsupervised`) and the
//! supervised driver (`Supervision::Supervised`) both resolve rungs through
//! [`Rung::walk`] (which iterates [`ExecutionPlan::order`], never raw
//! `target_names`) and both send the model rung through
//! [`ModelRung::send`], so breaker/cache/record semantics live in exactly
//! one function and cannot drift between walkers.

use std::future::Future;

use fluent_dag::resolver::ExecutionPlan;

use crate::decision::{Decision, DecisionBreaker, DecisionCache, DecisionError, DecisionTransport};

/// Ordered ladder rungs (owned; no clones or counters needed by callers).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rung {
    Sanitize,
    Rule,
    Cache,
    Model,
    Fallback,
}

impl Rung {
    /// Registry name (matches `LADDER_RUNGS` in [`crate::decision::dag`]).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Sanitize => "sanitize",
            Self::Rule => "rule",
            Self::Cache => "cache",
            Self::Model => "model",
            Self::Fallback => "fallback",
        }
    }

    /// Parse a registry name into its rung (`None` for unknown/stale names).
    fn parse(name: &str) -> Option<Self> {
        match name {
            "sanitize" => Some(Self::Sanitize),
            "rule" => Some(Self::Rule),
            "cache" => Some(Self::Cache),
            "model" => Some(Self::Model),
            "fallback" => Some(Self::Fallback),
            _ => None,
        }
    }

    /// Walk a plan in [`ExecutionPlan::order`], resolving each position to
    /// its rung through `target_names`. Positions naming an unknown rung
    /// (stale indices, registry drift) are skipped, mirroring
    /// [`ExecutionPlan::resolve_names`]; the canonical five-rung plan
    /// yields exactly [`Rung`] in canonical order.
    pub fn walk(plan: &ExecutionPlan) -> impl Iterator<Item = Self> + '_ {
        plan.order.iter().filter_map(|index| {
            plan.target_names
                .get(*index)
                .and_then(|name| Self::parse(name))
        })
    }
}

/// Which driver runs the walk: the canonical async walker
/// ([`fluent_wvr::ladder::first_accept_in_order`]) or the supervised
/// phased waves ([`SupervisedBatch`](fluent_concurrency::batch::SupervisedBatch)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Supervision {
    /// Direct async walk; sanitize/model/fallback run inline.
    Unsupervised,
    /// Supervised sync prefix wave, async model send, supervised fallback
    /// tail — all phase-gated on [`ExecutionPlan::order`].
    Supervised,
}

/// All owned inputs a ladder walk consumes ([`LadderInputs`] bundles them so
/// drivers share one signature). Borrowed gates (`cache`, `breaker`,
/// `transport`) are shared by reference; owned payloads move through the
/// rungs without per-rung clones.
pub struct LadderInputs<'a> {
    /// Deterministic verdict that wins before any other rung.
    pub rule: Option<Decision>,
    /// Bounded decision cache for the cache rung + model insert.
    pub cache: &'a DecisionCache,
    /// Cache key for lookup/insert.
    pub key: String,
    /// Whether the cache rung runs and model wins populate it.
    pub cacheable: bool,
    /// Consecutive-failure breaker gating the model send.
    pub breaker: &'a DecisionBreaker,
    /// Redaction/remote gate for the sanitize rung.
    pub transport: &'a DecisionTransport,
    /// Endpoint base URL for the sanitize gate.
    pub base_url: &'a str,
    /// Model name for the sanitize gate.
    pub model_name: &'a str,
    /// Raw prompt; the sanitize rung consumes it, the model rung receives
    /// only the redacted text.
    pub prompt: String,
    /// Static decision closing the walk.
    pub fallback: Decision,
}

/// Fixed size of the supervised prefix wave (sanitize + rule + cache +
/// fallback carriers): bounded by construction, asserted after the wave.
pub const PREFIX_WAVE_SIZE: usize = 4;

/// Terminal error predicate shared by both ladder drivers: only transport
/// failure (`Unavailable`) skips to fallback. Permanent rejections and
/// undecodable model output are task-value terminal in both walkers —
/// a `Decode` that fell through would launder an unmeasured answer as a
/// confident fallback trigger.
pub(crate) fn is_terminal_error(error: &DecisionError) -> bool {
    !matches!(error, DecisionError::Unavailable(_))
}

/// The model rung ([`ModelRung`]): breaker-gated async send with shared
/// record/cache semantics. Single home for the outcome table both drivers use —
/// `check` short-circuits an open breaker without sending; a success
/// records success and populates the cache unless degraded or
/// non-cacheable; `Unavailable` records a transport failure and stays a
/// skip-to-fallback signal; `Rejected`/`Decode` record permanent and stay
/// terminal.
///
/// All fields are shared references: the rung is `Copy` so walk closures
/// capture it by value without moves.
#[derive(Clone, Copy)]
pub struct ModelRung<'a> {
    /// Bounded decision cache for model-win insert.
    pub cache: &'a DecisionCache,
    /// Cache key for the model-win insert.
    pub key: &'a str,
    /// Whether model wins populate the cache.
    pub cacheable: bool,
    /// Consecutive-failure breaker gating the send.
    pub breaker: &'a DecisionBreaker,
}

impl ModelRung<'_> {
    /// Send `redacted` through `factory` with the shared outcome table.
    pub async fn send<MF, Fut>(
        &self,
        factory: MF,
        redacted: String,
    ) -> Result<Decision, DecisionError>
    where
        MF: FnOnce(String) -> Fut + Send,
        Fut: Future<Output = Result<Decision, DecisionError>> + Send,
    {
        // Tripped breaker short-circuits without sending; the walk
        // continues to the static fallback.
        let trial = self.breaker.acquire_trial()?;
        // Trial ownership spans the send: a dropped (canceled) send
        // releases via the guard without counting a failure, while every
        // completed send resolves through exactly one `record_*` below
        // (the guard's release is then a no-op).
        match factory(redacted).await {
            Ok(decision) => {
                trial.record_success();
                // Degraded successes answer once but never populate the
                // cache (mirrors `DecisionCache::get_or_decide`).
                if self.cacheable && !decision.degraded {
                    self.cache.insert(self.key.to_string(), decision.clone());
                }
                Ok(decision)
            }
            Err(DecisionError::Unavailable(detail)) => {
                trial.record_transport_failure();
                Err(DecisionError::Unavailable(detail))
            }
            Err(DecisionError::Rejected(detail)) => {
                trial.record_permanent();
                Err(DecisionError::Rejected(detail))
            }
            Err(DecisionError::Decode(detail)) => {
                trial.record_permanent();
                Err(DecisionError::Decode(detail))
            }
        }
    }
}

/// Find one completed unit output in a batch summary by rung name.
pub(crate) fn completed_output<'a>(
    summary: &'a fluent_concurrency::batch::SupervisedBatchSummary,
    name: &str,
) -> Option<&'a fluent_wvr::WorkOutput> {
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

/// Map a batch-registration refusal (unreachable: rung names are distinct)
/// into the decision domain without panicking.
pub(crate) fn batch_registration_error(
    error: &fluent_concurrency::batch::SupervisedBatchError,
) -> DecisionError {
    DecisionError::Unavailable(format!("supervised ladder wave refused rung: {error}"))
}
