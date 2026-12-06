//! Ladder composition: sanitize → deterministic rule → cache → model → static fallback.
//!
//! Single entry point: [`decide`]. The walk runs the five rungs in fixed
//! order through [`first_accept_in_order`](fluent_wvr::ladder::first_accept_in_order):
//! `Ok(Some)` wins, `Ok(None)` skips, `Err` continues unless the stop
//! predicate says terminal. `Unavailable` is a skip-to-fallback signal,
//! never a label; `Rejected` and `Decode` are terminal — including a
//! sanitize refusal, which gates before the rule rung. Both the single
//! walk and [`decide_batch_with_ladder`] send the model rung through the
//! shared [`send_model`] helper, so breaker/cache/record semantics live
//! in one function.
//!
//! The sanitize rung is an inline `transport.prepare` call feeding the
//! model factory, never a component: the walk stays a direct async walk
//! over a fixed rung array with no graph plan and no supervised waves.

use std::future::Future;

use crate::decision::{
    DecideBackend, DecideRequest, Decision, DecisionBreaker, DecisionCache, DecisionError,
    DecisionTransport,
};

/// Fixed ladder rungs in walk order (private vocabulary: callers name
/// outcomes via [`BatchRung`], never rung positions).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LadderRung {
    Sanitize,
    Rule,
    Cache,
    Model,
    Fallback,
}

/// Canonical walk order: sanitize → rule → cache → model → fallback.
const WALK: [LadderRung; 5] = [
    LadderRung::Sanitize,
    LadderRung::Rule,
    LadderRung::Cache,
    LadderRung::Model,
    LadderRung::Fallback,
];

/// Terminal error predicate shared by the walk and the batch path: only
/// transport failure (`Unavailable`) skips to fallback. Permanent
/// rejections and undecodable model output are task-value terminal — a
/// `Decode` that fell through would launder an unmeasured answer as a
/// confident fallback trigger.
fn is_terminal_error(error: &DecisionError) -> bool {
    !matches!(error, DecisionError::Unavailable(_))
}

/// All owned inputs a ladder walk consumes ([`LadderInputs`] bundles them
/// so the walk has one signature). Borrowed gates (`cache`, `breaker`,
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

/// Model rung send with shared breaker/cache/record semantics: a tripped
/// breaker short-circuits without sending; a success records success and
/// populates the cache unless degraded or non-cacheable; `Unavailable`
/// records a transport failure and stays a skip-to-fallback signal;
/// `Rejected`/`Decode` record permanent and stay terminal. A dropped
/// (canceled) send releases the trial via the guard without counting a
/// failure.
async fn send_model<MF, Fut>(
    breaker: &DecisionBreaker,
    cache: &DecisionCache,
    key: &str,
    cacheable: bool,
    factory: MF,
    redacted: String,
) -> Result<Decision, DecisionError>
where
    MF: FnOnce(String) -> Fut + Send,
    Fut: Future<Output = Result<Decision, DecisionError>> + Send,
{
    let trial = breaker.acquire_trial()?;
    match factory(redacted).await {
        Ok(decision) => {
            trial.record_success();
            // Degraded successes answer once but never populate the
            // cache (mirrors `DecisionCache::get_or_decide`).
            if cacheable && !decision.degraded {
                cache.insert(key.to_string(), decision.clone());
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

/// Run the full chain: sanitize → rule → cache → model → fallback.
///
/// `model` is a lazy factory so a rule/cache win never constructs the
/// send future. A model success populates `cache` under `key` when
/// `cacheable`.
///
/// ```rust
/// use fluent_llm::client::block_on;
/// use fluent_llm::decision::{decide, LadderInputs, Decision, DecisionBreaker, DecisionCache, DecisionError, DecisionTransport};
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
/// let out = block_on(decide(
///     LadderInputs {
///         rule: Some(rule),
///         cache: &DecisionCache::try_new(4).expect("cache"),
///         key: "k".to_string(),
///         cacheable: true,
///         breaker: &DecisionBreaker::new(3, 60_000).expect("breaker"),
///         transport: &DecisionTransport::local_only(),
///         base_url: "http://127.0.0.1:8080",
///         model_name: "m",
///         prompt: "hello".to_string(),
///         fallback: Decision::from_distribution(
///             "FALLBACK",
///             vec![("FALLBACK".to_string(), 1.0)],
///             "m".to_string(),
///             1,
///             0,
///             false,
///         )
///         .expect("fallback"),
///     },
///     |redacted| async move {
///         assert_eq!(redacted, "hello");
///         Err::<Decision, _>(DecisionError::Unavailable("down".to_string()))
///     },
/// ))
/// .expect("ladder");
/// assert_eq!(out.label, "RULE");
/// ```
pub async fn decide<MF, Fut>(inputs: LadderInputs<'_>, model: MF) -> Result<Decision, DecisionError>
where
    MF: FnOnce(String) -> Fut + Send,
    Fut: Future<Output = Result<Decision, DecisionError>> + Send,
{
    // Owned rung payloads move into the walk (no per-rung clone): the rule
    // fires once on its rung, the fallback once on its rung, the factory
    // once on the model rung, the prompt once on the sanitize rung (whose
    // redacted text is stashed for the model rung). The closure is `FnMut`,
    // so each `take` runs at most once.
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
    let mut rule = rule;
    let mut fallback = Some(fallback);
    let mut model = Some(model);
    let mut prompt = Some(prompt);
    let mut redacted: Option<String> = None;
    // Hoisted borrow: both the model rung and the cache arm share one
    // `&str` so the walk closures capture `Copy` references, never `key`.
    let cache_key = key.as_str();
    let outcome = fluent_wvr::ladder::first_accept_in_order(
        WALK,
        |rung| {
            let rule = if rung == LadderRung::Rule {
                rule.take()
            } else {
                None
            };
            let fallback = if rung == LadderRung::Fallback {
                fallback.take()
            } else {
                None
            };
            let factory = if rung == LadderRung::Model {
                model.take()
            } else {
                None
            };
            // The sanitize gate is synchronous: redact now, stash the text
            // for the model rung; a refusal becomes this rung's error, and
            // the stop predicate below keeps it terminal.
            let sanitized: Option<Result<(), DecisionError>> = if rung == LadderRung::Sanitize {
                if let Some(text) = prompt.take() {
                    match transport.prepare(base_url, model_name, text) {
                        Ok(prepared) => {
                            redacted = Some(prepared.text);
                            Some(Ok(()))
                        }
                        Err(error) => Some(Err(error)),
                    }
                } else {
                    debug_assert!(false, "sanitize rung runs once");
                    Some(Ok(()))
                }
            } else {
                None
            };
            // The model rung sends the sanitized text, never the raw prompt.
            let send_text: Option<String> = if rung == LadderRung::Model {
                redacted.take()
            } else {
                None
            };
            async move {
                match rung {
                    LadderRung::Sanitize => {
                        if let Some(result) = sanitized {
                            result.map(|()| None)
                        } else {
                            debug_assert!(false, "sanitize rung runs once");
                            Ok(None)
                        }
                    }
                    LadderRung::Rule => Ok(rule.map(|d| {
                        let mut hit = d;
                        hit.cached = false;
                        hit
                    })),
                    LadderRung::Cache => {
                        if cacheable {
                            Ok(cache.get(cache_key))
                        } else {
                            Ok(None)
                        }
                    }
                    LadderRung::Model => {
                        let Some(factory) = factory else {
                            debug_assert!(false, "model rung runs once");
                            return Ok(None);
                        };
                        let Some(text) = send_text else {
                            debug_assert!(false, "sanitize rung must run before model");
                            return Ok(None);
                        };
                        send_model(breaker, cache, cache_key, cacheable, factory, text)
                            .await
                            .map(Some)
                    }
                    LadderRung::Fallback => {
                        let Some(fallback) = fallback else {
                            debug_assert!(false, "fallback rung runs once");
                            return Ok(None);
                        };
                        Ok(Some(fallback))
                    }
                }
            }
        },
        is_terminal_error,
    )
    .await;
    match outcome {
        Ok(Some(decision)) => Ok(decision),
        // The fallback rung always yields `Some`, so exhaustion here is a
        // walker bug, not a verdict.
        Ok(None) => unreachable!("fallback rung always yields a decision"),
        Err(error) => Err(error),
    }
}

/// Which rung served one row of [`decide_batch_with_ladder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchRung {
    /// Per-row rule bypass fired without dialing.
    Rule,
    /// Shared-cache hit served without dialing.
    Cache,
    /// Backend judgment for a cache/rule miss.
    Judged,
    /// Unserved: breaker open (never dialed) — the caller applies its
    /// own fallback.
    Fallback,
}

/// One row of [`decide_batch_with_ladder`]: the serving rung plus the
/// decision, if any was produced. `decision` is `None` exactly when the
/// row was never judged (open breaker, backend error).
#[derive(Debug, Clone)]
pub struct BatchRungOutcome {
    pub rung: BatchRung,
    pub decision: Option<Decision>,
}

/// Batched ladder over owned requests: per-row rule bypasses and shared
/// cache hits resolve without dialing, then the remaining misses share
/// ONE backend batch under a single RAII trial. Breaker accounting is
/// exact (one record per batch call): any transport failure records a
/// transport failure, else any permanent error records permanent, else
/// success. Non-degraded judgments populate under the row's explicit cache
/// key (`None` = non-cacheable). `question_id` is never a cache key — it
/// stays the calibration-point name on every returned decision. A panicking
/// backend releases the trial via drop instead of wedging half-open.
///
/// Cache identity rides `keys`, aligned with `requests` (`None` rows skip
/// the cache entirely): rows sharing one `question_id` must still pass
/// distinct keys, or they collide. Misses dispatch through
/// `backend.decide_batch` as given — scrub requests through a `Decider`
/// (or the `SyncJudge` twin) before calling.
pub async fn decide_batch_with_ladder(
    rules: &[Option<Decision>],
    cache: &DecisionCache,
    breaker: &DecisionBreaker,
    backend: &dyn DecideBackend,
    requests: Vec<DecideRequest>,
    keys: &[Option<String>],
) -> Vec<BatchRungOutcome> {
    let mut outcomes: Vec<Option<BatchRungOutcome>> = (0..requests.len()).map(|_| None).collect();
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
        return outcomes
            .into_iter()
            .map(|slot| {
                slot.unwrap_or(BatchRungOutcome {
                    rung: BatchRung::Fallback,
                    decision: None,
                })
            })
            .collect();
    }
    let Ok(trial) = breaker.acquire_trial() else {
        for index in miss_positions {
            outcomes[index] = Some(BatchRungOutcome {
                rung: BatchRung::Fallback,
                decision: None,
            });
        }
        return outcomes
            .into_iter()
            .map(|slot| {
                slot.unwrap_or(BatchRungOutcome {
                    rung: BatchRung::Fallback,
                    decision: None,
                })
            })
            .collect();
    };
    // Decision-point identity rides the request, not the backend reply:
    // restore it per row (as `Decider` does) so rung outcomes name the
    // asked point, never an empty string.
    let miss_ids: Vec<String> = miss_requests
        .iter()
        .map(|request| request.question_id.clone())
        .collect();
    let miss_keys: Vec<Option<String>> = miss_positions
        .iter()
        .map(|&index| keys.get(index).and_then(Option::clone))
        .collect();
    let batch = backend.decide_batch(miss_requests).await;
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
    // Unfilled miss slots (short backend batch) fail closed as judged.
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
    outcomes
        .into_iter()
        .map(|slot| {
            slot.unwrap_or(BatchRungOutcome {
                rung: BatchRung::Fallback,
                decision: None,
            })
        })
        .collect()
}
