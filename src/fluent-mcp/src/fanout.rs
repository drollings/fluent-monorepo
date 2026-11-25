//! Concurrent multi-source fan-out: one query, every in-scope source,
//! per-source budgets, deterministic order.
//!
//! Concurrency composes `fluent_concurrency::pool::ResultPool`
//! (`submit_all` ordered fan-out — the one fan-out combinator, never a
//! hand-rolled spawn loop). Blocking source calls ride
//! `tokio::task::spawn_blocking` inside the pool worker (a sanctioned
//! offload site) so the wall-clock budget truncates even backends that
//! block instead of await; the submitter never waits past the budget.
//! No retries inside fan-out by design (one wave, one bound per
//! source): a future daemon caller composes `common_core::retry`
//! around the wave instead (M15 reuse verdict).

use crate::registry::{RegistryError, SourceRegistry};
use crate::source::{KnowledgeSource, RankedHit, SourceError};
use crate::taxonomy::{NodeId, Scope};
use common_core::sort::sorted_by_vec;
use std::sync::Arc;
use std::time::Duration;

/// Default per-source hit cap: enough for a first page of evidence per
/// node without letting one noisy source flood the merge.
pub const DEFAULT_PER_SOURCE_LIMIT: usize = 10;

/// Default per-source wall-clock budget: 200ms estimated p99 × 10
/// headroom. The estimate comes from the guidance cost targets (full
/// single-source search with semantic recall budgets ~100ms; ×2 for
/// the p99 tail); the ×10 headroom covers cold page caches, lock
/// contention, and loaded runners. Fixture-measured fan-out overhead
/// (p99 ≈ 0.1ms over 200 runs) is three orders of magnitude below
/// either term, so fixtures never flake on this budget. Revisit
/// trigger: the guidance adapter measures a real single-source p99 —
/// recompute from that measurement, not from this estimate.
pub const DEFAULT_PER_SOURCE_TIMEOUT: Duration = Duration::from_secs(2);

/// Default worker cap: one wave covers an eight-node federation with
/// one blocking thread per source — 8 of the runtime's 512 blocking
/// threads per query, so one federated query cannot starve serving
/// work. Measured, not guessed: 16 × 50ms sources complete in
/// ceil(16/cap) × 50ms (401/201/101/51ms for caps 2/4/8/16) — the cap
/// waves with zero added overhead per wave. Revisit trigger:
/// federation growth past 8 nodes or adapter latency profiles saying
/// otherwise.
pub const DEFAULT_MAX_CONCURRENCY: usize = 8;

/// Per-source budgets for one fan-out: a hit-count cap, a wall-clock
/// cap, and a worker cap. Overruns truncate to a marked abstention —
/// the slow source is contained, never silent and never stalling the
/// merge.
///
/// The wall-clock budget bounds the waiter, never the work: a timed-out
/// `spawn_blocking` backend runs to completion detached (aborting the
/// handle cannot stop the thread — it would report containment while
/// the pool still leaks). The in-flight overrun gauge on the registry
/// observes the leak instead: increment on timeout fire, decrement
/// when the detached task completes. The count is a load signal only
/// and never steers serving without a calibration entry authorizing it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FanoutBudgets {
    /// Hits requested from each source (and the post-filter ceiling).
    pub per_source_limit: usize,
    /// Wall-clock budget per source.
    pub per_source_timeout: Duration,
    /// Worker ceiling for one fan-out; sources beyond it wave. Clamped
    /// to at least one (a zero cap degrades, never hangs).
    pub max_concurrency: usize,
}

impl FanoutBudgets {
    /// Explicit count + wall-clock budgets with the default worker cap.
    #[must_use]
    pub fn new(per_source_limit: usize, per_source_timeout: Duration) -> Self {
        Self {
            per_source_limit,
            per_source_timeout,
            max_concurrency: DEFAULT_MAX_CONCURRENCY,
        }
    }

    /// Override the worker ceiling; chainable, zero-tolerant (a zero
    /// cap clamps to one at fan-out time).
    #[must_use]
    pub fn with_max_concurrency(mut self, max_concurrency: usize) -> Self {
        self.max_concurrency = max_concurrency;
        self
    }
}

impl Default for FanoutBudgets {
    /// Debate-free defaults for hermetic use; serving paths set
    /// measured values instead.
    fn default() -> Self {
        Self {
            per_source_limit: DEFAULT_PER_SOURCE_LIMIT,
            per_source_timeout: DEFAULT_PER_SOURCE_TIMEOUT,
            max_concurrency: DEFAULT_MAX_CONCURRENCY,
        }
    }
}

/// In-flight overrun count: how many timed-out backends are still
/// running detached. Cloned cheaply (one atomic behind one `Arc`);
/// the waiter increments on timeout fire and a detached watcher
/// decrements when that backend finally answers.
#[derive(Debug, Clone, Default)]
pub struct OverrunGauge {
    inner: Arc<std::sync::atomic::AtomicUsize>,
}

impl OverrunGauge {
    /// Zero overruns observed.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }

    /// Current in-flight overrun count (advisory load signal).
    #[must_use]
    pub fn load(&self) -> usize {
        self.inner.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Record one timeout fire.
    pub(crate) fn inc(&self) {
        self.inner.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// Record one detached completion.
    pub(crate) fn dec(&self) {
        self.inner.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// One source's answer inside a fan-out: its hits plus its gate
/// result. An emptied source — no hits, filtered-out hits, backend
/// error, or budget overrun — reports `abstained: true`: a marked
/// abstention downstream, never silence and never junk.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceOutcome {
    /// Source node; the provenance of every hit inside `hits`.
    pub node: NodeId,
    /// Scope-filtered hits, best first, at most the count budget.
    pub hits: Vec<RankedHit>,
    /// True when this source contributed no hits for any reason.
    pub abstained: bool,
    /// True when the wall-clock budget cut this source off.
    pub truncated: bool,
    /// Backend failure, if any (budget overruns included). `None` on
    /// success — including the success of answering nothing.
    pub error: Option<SourceError>,
}

/// In-scope sources in node-id order. Determinism starts here: the
/// pool preserves submission order, so sorting the submission fixes
/// the outcome order however the registry hashed them.
fn resolve_sources(
    registry: &SourceRegistry,
    scope: &Scope,
) -> Result<Vec<Arc<dyn KnowledgeSource>>, RegistryError> {
    let mut sources = match scope {
        Scope::All => registry.sources(),
        Scope::Node(node) | Scope::Subtree { node, .. } => vec![registry.get(node)?],
    };
    sources = sorted_by_vec(sources, |a, b| a.node_id().0.cmp(&b.node_id().0));
    Ok(sources)
}

/// Query every in-scope source concurrently and return one outcome
/// per source in node-id order: hits where the source answered, a
/// marked abstention where it did not. Unknown scopes fail closed
/// (an error, never an accidental all-or-nothing).
pub async fn fan_out(
    registry: &SourceRegistry,
    scope: &Scope,
    query: &str,
    budgets: &FanoutBudgets,
) -> Result<Vec<SourceOutcome>, RegistryError> {
    let sources = resolve_sources(registry, scope)?;
    if sources.is_empty() {
        return Ok(Vec::new());
    }
    let node_ids: Vec<NodeId> = sources.iter().map(|s| s.node_id().clone()).collect();
    let limit = budgets.per_source_limit;
    let timeout = budgets.per_source_timeout;
    let gauge = registry.overrun_gauge();
    // The queue holds the whole submission (fail-fast push never
    // trips); only the worker count is capped, so excess sources wave.
    let workers = sources.len().min(budgets.max_concurrency.max(1));
    let query = query.to_string();
    let scope = scope.clone();
    let pool = fluent_concurrency::pool::ResultPool::new(
        fluent_concurrency::tokio_runtime(),
        workers,
        sources.len(),
        move |source: Arc<dyn KnowledgeSource>| {
            let query = query.clone();
            let scope = scope.clone();
            let gauge = gauge.clone();
            async move {
                let node = source.node_id().clone();
                let mut task = tokio::task::spawn_blocking(move || source.search(&query, limit));
                // Biased toward completion: a backend that answered as
                // the budget expired counts as answered, not overrun.
                // Timeout bounds the wait only — the work continues
                // detached and the gauge observes it till it lands.
                let outcome = tokio::select! {
                    biased;
                    result = &mut task => match result {
                        Err(_join) => SourceOutcome {
                            node,
                            hits: Vec::new(),
                            abstained: true,
                            truncated: true,
                            error: Some(SourceError::Unavailable("source task failed".to_string())),
                        },
                        Ok(Err(error)) => SourceOutcome {
                            node,
                            hits: Vec::new(),
                            abstained: true,
                            truncated: false,
                            error: Some(error),
                        },
                        Ok(Ok(found)) => {
                            let hits: Vec<RankedHit> = found
                                .into_iter()
                                .filter(|hit| scope.covers(&node, &hit.path))
                                .take(limit)
                                .collect();
                            let abstained = hits.is_empty();
                            SourceOutcome {
                                node,
                                hits,
                                abstained,
                                truncated: false,
                                error: None,
                            }
                        }
                    },
                    () = tokio::time::sleep(timeout) => {
                        gauge.inc();
                        tokio::spawn(async move {
                            let _ = task.await;
                            gauge.dec();
                        });
                        SourceOutcome {
                            node,
                            hits: Vec::new(),
                            abstained: true,
                            truncated: true,
                            error: Some(SourceError::Unavailable(
                                "per-source wall-clock budget exceeded".to_string(),
                            )),
                        }
                    }
                };
                Ok::<SourceOutcome, std::convert::Infallible>(outcome)
            }
        },
    );
    let results = pool.submit_all(sources, None).await;
    pool.shutdown().await;
    Ok(results
        .into_iter()
        .zip(node_ids)
        .map(|(result, node)| match result {
            Ok(outcome) => outcome,
            // Unreachable with a queue sized to the submission, kept
            // total so a pool failure degrades to a marked abstention
            // instead of a panic.
            Err(_) => SourceOutcome {
                node,
                hits: Vec::new(),
                abstained: true,
                truncated: false,
                error: Some(SourceError::Unavailable("fan-out pool failed".to_string())),
            },
        })
        .collect())
}

#[cfg(test)]
#[path = "../tests/fanout.rs"]
mod tests;
