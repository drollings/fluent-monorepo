//! Sync bridge over the async decide seam for sync gates.
//!
//! A `SyncJudge` pairs one [`LlmClient`](crate::client::LlmClient) with a
//! caller-owned [`DecidePool`](super::bulk::DecidePool) and answers owned
//! [`DecideRequest`](super::backend::DecideRequest)s from synchronous code.
//! The bridge is always [`block_on`](common_core::runtime::block_on): the
//! process-wide multi-thread runtime outlives the call (pooled connections
//! never lose their driver) and concurrent sync callers make progress
//! together instead of serializing. No per-call runtime is ever built.
//!
//! Which path answers mirrors the async seam exactly: a configured
//! [`DecideBackend`](super::backend::DecideBackend) takes its
//! multi-question path (or sequential adapter); otherwise requests fan out
//! over the pool through the same job mapping as every other pool path
//! (`decide_bulk_requests`). Redaction and audit ride the client's
//! [`DecisionTransport`](super::transport::DecisionTransport), so a remote
//! endpoint still requires the explicit opt-in plus hook.
//!
//! This bridge measures transport liveness, never task-value correctness:
//! gate what it returns with a calibrated gate before serving or caching.

use crate::client::LlmClient;
use crate::decision::{BulkAdmission, DecidePool, DecideRequest, Decision, DecisionError};

/// Sync judge over the async decide seam: one client plus an optional
/// pool, answering owned requests from synchronous code.
///
/// Build this inside the runtime that will outlive the judge (async main,
/// server setup): the pool's workers spawn on the ambient runtime, so a
/// judge built on a per-call runtime strands its workers exactly like any
/// other pooled resource. Backend-only judges (`for_backend`) spawn no
/// workers at all. Calls may come from any thread.
pub struct SyncJudge {
    client: LlmClient,
    pool: Option<DecidePool>,
}

impl SyncJudge {
    /// Bind `client` to a fresh pool sized `cap`/`queue_capacity`
    /// (degenerate bounds clamp to 1, matching the ephemeral path).
    /// The pool is reclaimed by [`shutdown`](Self::shutdown) or
    /// [`shutdown_blocking`](Self::shutdown_blocking).
    ///
    /// Callable from bare synchronous code: pool workers spawn on the
    /// ambient runtime when there is one, otherwise on the shared bridge
    /// runtime — which outlives every judge, so the pool never strands.
    /// (Never a runtime built for this one call.)
    #[must_use]
    pub fn new(client: LlmClient, cap: usize, queue_capacity: usize) -> Self {
        if client.decider.decide_backend.is_some() {
            return Self { client, pool: None };
        }
        let pool = if tokio::runtime::Handle::try_current().is_ok() {
            DecidePool::new(
                fluent_concurrency::tokio_runtime(),
                &client,
                cap,
                queue_capacity,
            )
        } else {
            common_core::runtime::block_on(async {
                DecidePool::new(
                    fluent_concurrency::tokio_runtime(),
                    &client,
                    cap,
                    queue_capacity,
                )
            })
        };
        Self {
            client,
            pool: Some(pool),
        }
    }

    /// Backend-only judge: no pool workers, no strand risk. Without
    /// a backend the sequential adapter answers (slower, always correct).
    #[must_use]
    pub fn for_backend(client: LlmClient) -> Self {
        Self { client, pool: None }
    }

    /// Judge many owned requests synchronously, preserving input order.
    /// A configured backend takes its multi-question path; otherwise the
    /// bounded pool fans out. An invalid request fails closed per item
    /// through the backend's own taxonomy, never with a panic.
    ///
    /// Call from synchronous code. Inside a running runtime the future is
    /// driven on the ambient runtime (`block_on`, parking the worker on
    /// multi-thread exactly like `Limiter::run_sync`); with no ambient
    /// runtime it bridges on the process-wide shared runtime — never a
    /// runtime built for this one call.
    ///
    /// The legacy bridge keeps its contexts for existing callers; new
    /// call sites that cannot prove a blocking thread should prefer
    /// [`try_decide_batch`](Self::try_decide_batch).
    #[must_use = "the returned judgments do no work until read, but the sends already happened"]
    pub fn decide_batch(
        &self,
        requests: Vec<DecideRequest>,
    ) -> Vec<Result<Decision, DecisionError>> {
        common_core::runtime::block_on(self.decide_batch_async(requests))
    }

    /// Fallible bridge for supported sync uses: same dispatch as
    /// [`decide_batch`](Self::decide_batch) except the ambiguous
    /// current-thread context is a typed refusal instead of a `block_on`
    /// panic. The future is returned unpolled on refusal. Prefer this at
    /// call sites that cannot prove a blocking thread; use
    /// [`decide_batch`](Self::decide_batch) only where the legacy
    /// multi-thread/no-runtime contexts are established.
    pub fn try_decide_batch(
        &self,
        requests: Vec<DecideRequest>,
    ) -> Result<Vec<Result<Decision, DecisionError>>, common_core::runtime::BridgeError> {
        let fut = self.decide_batch_async(requests);
        common_core::runtime::block_on_checked(fut)
    }

    /// Explicit blocking-thread boundary: drives the batch even on a
    /// current-thread runtime the caller knows may block (a
    /// `spawn_blocking` worker, or a thread already driving a runtime via
    /// an outer `block_on`). Calling this from an async driver task
    /// panics; ambiguous call sites must use
    /// [`try_decide_batch`](Self::try_decide_batch) instead.
    pub fn decide_batch_on_blocking_thread(
        &self,
        requests: Vec<DecideRequest>,
    ) -> Result<Vec<Result<Decision, DecisionError>>, common_core::runtime::BridgeError> {
        let fut = self.decide_batch_async(requests);
        common_core::runtime::block_on_blocking_thread(fut)
    }

    /// Async body behind [`decide_batch`](Self::decide_batch): backend
    /// path when configured, bounded pool fan-out otherwise, sequential
    /// adapter when neither exists (backend-only judge, no backend set).
    async fn decide_batch_async(
        &self,
        requests: Vec<DecideRequest>,
    ) -> Vec<Result<Decision, DecisionError>> {
        if self.client.decider.decide_backend.is_some() {
            self.client.decide_batch_requests(requests, None).await
        } else if let Some(pool) = &self.pool {
            crate::decision::decide_bulk_requests(pool, requests, BulkAdmission::FailFast, None)
                .await
        } else {
            self.client.decide_batch_requests(requests, None).await
        }
    }

    /// Shut the pool down: close the queue and await the workers.
    /// Backend-only judges hold no pool, so shutdown is a no-op.
    pub async fn shutdown(self) {
        if let Some(pool) = self.pool {
            pool.shutdown().await;
        }
    }

    /// Blocking [`shutdown`](Self::shutdown) for synchronous owners.
    pub fn shutdown_blocking(self) {
        common_core::runtime::block_on(self.shutdown());
    }

    /// Sync batched ladder over the async combinator: per-row rule and
    /// cache hits resolve without dialing, misses dispatch through the
    /// client's own async seam (backend, pool, and transport honored —
    /// never an ignored `&self`), and non-degraded judgments populate the
    /// cache under the row's explicit key. The ambiguous current-thread
    /// context is a typed refusal instead of a `block_on` panic. `keys`
    /// align with `requests` (`None` = non-cacheable); `question_id` stays
    /// the calibration-point name on every outcome.
    pub fn decide_batch_with_ladder(
        &self,
        rules: &[Option<Decision>],
        cache: &crate::decision::DecisionCache,
        breaker: &crate::decision::DecisionBreaker,
        requests: Vec<DecideRequest>,
        keys: &[Option<String>],
    ) -> Result<Vec<crate::decision::BatchRungOutcome>, common_core::runtime::BridgeError> {
        use crate::decision::{BatchRung, BatchRungOutcome, DecisionError};
        let mut outcomes: Vec<Option<BatchRungOutcome>> =
            (0..requests.len()).map(|_| None).collect();
        let mut miss_positions: Vec<usize> = Vec::new();
        let mut miss_requests: Vec<DecideRequest> = Vec::new();
        for (index, request) in requests.into_iter().enumerate() {
            if let Some(rule) = rules.get(index).and_then(Option::clone) {
                outcomes[index] = Some(BatchRungOutcome {
                    rung: BatchRung::Rule,
                    decision: Some(rule),
                });
                continue;
            }
            let key = keys.get(index).and_then(Option::as_ref);
            if let Some(key) = key
                && let Some(hit) = cache.get(key)
            {
                outcomes[index] = Some(BatchRungOutcome {
                    rung: BatchRung::Cache,
                    decision: Some(hit),
                });
                continue;
            }
            miss_positions.push(index);
            miss_requests.push(request);
        }
        if miss_requests.is_empty() {
            return Ok(outcomes
                .into_iter()
                .map(|slot| {
                    slot.unwrap_or(BatchRungOutcome {
                        rung: BatchRung::Fallback,
                        decision: None,
                    })
                })
                .collect());
        }
        // Breaker-open rows are never dialed: report Fallback without
        // touching the bridge (an open breaker is backpressure, not a
        // bridge refusal — the outcomes still resolve `Ok`).
        let Ok(trial) = breaker.acquire_trial() else {
            for index in miss_positions {
                outcomes[index] = Some(BatchRungOutcome {
                    rung: BatchRung::Fallback,
                    decision: None,
                });
            }
            return Ok(outcomes
                .into_iter()
                .map(|slot| {
                    slot.unwrap_or(BatchRungOutcome {
                        rung: BatchRung::Fallback,
                        decision: None,
                    })
                })
                .collect());
        };
        let miss_ids: Vec<String> = miss_requests
            .iter()
            .map(|request| request.question_id.clone())
            .collect();
        let miss_keys: Vec<Option<String>> = miss_positions
            .iter()
            .map(|&index| keys.get(index).and_then(Option::clone))
            .collect();
        // Misses run through the client's own async seam — backend path,
        // pool fan-out, and transport redaction exactly as `decide_batch`.
        // The checked bridge refuses the ambiguous current-thread context
        // instead of panicking.
        let batch = common_core::runtime::block_on_checked(self.decide_batch_async(miss_requests))?;
        let mut saw_unavailable = false;
        let mut saw_permanent = false;
        for (((position, question_id), key), outcome) in miss_positions
            .into_iter()
            .zip(miss_ids)
            .zip(miss_keys)
            .zip(batch)
        {
            match outcome {
                Ok(mut decision) => {
                    decision.question_id = question_id;
                    if !decision.degraded
                        && let Some(key) = key
                    {
                        cache.insert(key, decision.clone());
                    }
                    outcomes[position] = Some(BatchRungOutcome {
                        rung: BatchRung::Judged,
                        decision: Some(decision),
                    });
                }
                Err(DecisionError::Unavailable(_)) => {
                    saw_unavailable = true;
                    outcomes[position] = Some(BatchRungOutcome {
                        rung: BatchRung::Judged,
                        decision: None,
                    });
                }
                Err(_) => {
                    saw_permanent = true;
                    outcomes[position] = Some(BatchRungOutcome {
                        rung: BatchRung::Judged,
                        decision: None,
                    });
                }
            }
        }
        for slot in &mut outcomes {
            if slot.is_none() {
                *slot = Some(BatchRungOutcome {
                    rung: BatchRung::Judged,
                    decision: None,
                });
                saw_permanent = true;
            }
        }
        if saw_unavailable {
            trial.record_transport_failure();
        } else if saw_permanent {
            trial.record_permanent();
        } else {
            trial.record_success();
        }
        Ok(outcomes
            .into_iter()
            .map(|slot| {
                slot.unwrap_or(BatchRungOutcome {
                    rung: BatchRung::Fallback,
                    decision: None,
                })
            })
            .collect())
    }

    /// Fallible blocking shutdown: same as [`shutdown_blocking`](Self::shutdown_blocking)
    /// except the ambiguous current-thread context is a typed refusal.
    /// Backend-only judges hold no pool, so shutdown needs no driver and
    /// succeeds without bridging.
    pub fn try_shutdown_blocking(self) -> Result<(), common_core::runtime::BridgeError> {
        if self.pool.is_none() {
            return Ok(());
        }
        common_core::runtime::block_on_checked(self.shutdown())
    }
}
