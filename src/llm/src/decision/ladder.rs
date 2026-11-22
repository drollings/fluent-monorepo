//! Ladder composition: sanitize → deterministic rule → cache → model → static fallback.
//!
//! The full chain walks the canonical async `first_accept_in_order` (no new
//! walker): `Ok(Some)` wins, `Ok(None)` skips, `Err` continues unless the
//! stop predicate says terminal. `Unavailable` is a skip-to-fallback signal,
//! never a label; only `Rejected` is terminal — including a sanitize refusal,
//! which gates before the rule rung.

use std::future::Future;

use crate::decision::{Decision, DecisionBreaker, DecisionCache, DecisionError, DecisionTransport};

/// Ordered ladder rungs (owned; no clones or counters needed by callers).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rung {
    Sanitize,
    Rule,
    Cache,
    Model,
    Fallback,
}

/// Run the full chain (local-only delegate; canonical path is [`decide_with_ladder_sanitized`]).
///
/// Canonical path is [`decide_with_ladder_sanitized`] with an explicit
/// transport: pass `DecisionTransport::local_only()` over loopback with the
/// real prompt to sanitize before any other rung. This delegate forwards with
/// a local-only transport over loopback and an empty prompt (byte-identical
/// passthrough), so the sanitize rung below is a no-op skip and the walk
/// matches the sanitized behavior exactly. New code must call the sanitized
/// variant directly; this shim exists for external callers and doctests only.
///
/// `model` is a lazy factory so a rule/cache win never constructs the send
/// future. A model success populates `cache` under `key` when `cacheable`.
///
/// ```rust
/// use fluent_llm::client::block_on;
/// use fluent_llm::decision::{decide_with_ladder, Decision, DecisionBreaker, DecisionCache};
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
/// let out = block_on(decide_with_ladder(
///     Some(rule),
///     &DecisionCache::try_new(4).expect("cache"),
///     "k".to_string(),
///     true,
///     &DecisionBreaker::new(3, 60_000).expect("breaker"),
///     || async { unreachable!("rule wins first") },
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
pub async fn decide_with_ladder<MF, Fut>(
    rule: Option<Decision>,
    cache: &DecisionCache,
    key: String,
    cacheable: bool,
    breaker: &DecisionBreaker,
    model: MF,
    fallback: Decision,
) -> Result<Decision, DecisionError>
where
    MF: FnOnce() -> Fut + Send,
    Fut: Future<Output = Result<Decision, DecisionError>> + Send,
{
    // Backward-compatible shim: local-only transport over loopback always
    // passes prompts through byte-identical, so the sanitize rung below is
    // a no-op skip and the walk matches the pre-sanitize behavior exactly.
    decide_with_ladder_sanitized(
        rule,
        cache,
        key,
        cacheable,
        breaker,
        &DecisionTransport::local_only(),
        "http://127.0.0.1",
        "",
        String::new(),
        |_redacted: String| model(),
        fallback,
    )
    .await
}

/// Run the full chain with a sanitize rung first.
///
/// `transport`/`base_url`/`model_name` gate `prompt` before any other rung:
/// the redacted text feeds the model factory, and a refusal (`Rejected`)
/// is terminal — the walk never reaches rule, cache, model, or fallback.
/// On success the sanitize rung skips with the redacted prompt stashed for
/// the model rung; rule/cache/fallback behave as in [`decide_with_ladder`].
///
/// ```rust
/// use fluent_llm::client::block_on;
/// use fluent_llm::decision::{
///     decide_with_ladder_sanitized, Decision, DecisionBreaker, DecisionCache,
///     DecisionError, DecisionTransport,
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
/// let out = block_on(decide_with_ladder_sanitized(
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
pub async fn decide_with_ladder_sanitized<MF, Fut>(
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
    // The walk order rides the DAG plan: any rung reorder must go through
    // `decision::dag::ladder_plan` (single home for the chain topology).
    debug_assert!(
        super::dag::ladder_plan()
            .target_names
            .iter()
            .map(String::as_str)
            .eq(["sanitize", "rule", "cache", "model", "fallback"]),
        "ladder walk order drifted from ExecutionPlan"
    );
    // Owned rung payloads move into the walk (no per-rung clone): the rule
    // fires once on its rung, the fallback once on its rung, the factory
    // once on the model rung, the prompt once on the sanitize rung (whose
    // redacted text is stashed for the model rung). The closure is `FnMut`,
    // so each `take` runs at most once.
    let mut rule = rule;
    let mut fallback = Some(fallback);
    let mut model = Some(model);
    let mut prompt = Some(prompt);
    let mut redacted: Option<String> = None;
    let outcome = fluent_wvr::ladder::first_accept_in_order(
        [
            Rung::Sanitize,
            Rung::Rule,
            Rung::Cache,
            Rung::Model,
            Rung::Fallback,
        ],
        |rung| {
            let rule = if rung == Rung::Rule {
                rule.take()
            } else {
                None
            };
            let fallback = if rung == Rung::Fallback {
                fallback.take()
            } else {
                None
            };
            let factory = if rung == Rung::Model {
                model.take()
            } else {
                None
            };
            // The sanitize gate is synchronous: redact now, stash the text
            // for the model rung; a refusal becomes this rung's error, and
            // the stop predicate below keeps it terminal.
            let sanitized: Option<Result<(), DecisionError>> = if rung == Rung::Sanitize {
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
            let send_text: Option<String> = if rung == Rung::Model {
                redacted.take()
            } else {
                None
            };
            let cache_key = key.as_str();
            async move {
                match rung {
                    Rung::Sanitize => {
                        if let Some(result) = sanitized {
                            result.map(|()| None)
                        } else {
                            debug_assert!(false, "sanitize rung runs once");
                            Ok(None)
                        }
                    }
                    Rung::Rule => Ok(rule.map(|d| {
                        let mut hit = d;
                        hit.cached = false;
                        hit
                    })),
                    Rung::Cache => {
                        if cacheable {
                            Ok(cache.get(cache_key))
                        } else {
                            Ok(None)
                        }
                    }
                    Rung::Model => {
                        // Tripped breaker short-circuits without sending; the
                        // walk continues to the static fallback.
                        breaker.check()?;
                        let Some(factory) = factory else {
                            debug_assert!(false, "model rung runs once");
                            return Ok(None);
                        };
                        let Some(text) = send_text else {
                            debug_assert!(false, "sanitize rung must run before model");
                            return Ok(None);
                        };
                        match factory(text).await {
                            Ok(decision) => {
                                breaker.record_success();
                                // Degraded successes answer once but never
                                // populate the cache (see `get_or_decide`).
                                if cacheable && !decision.degraded {
                                    cache.insert(cache_key.to_string(), decision.clone());
                                }
                                Ok(Some(decision))
                            }
                            Err(DecisionError::Unavailable(detail)) => {
                                breaker.record_transport_failure();
                                Err(DecisionError::Unavailable(detail))
                            }
                            Err(DecisionError::Rejected(detail)) => {
                                breaker.record_permanent();
                                Err(DecisionError::Rejected(detail))
                            }
                            Err(DecisionError::Decode(detail)) => {
                                breaker.record_permanent();
                                Err(DecisionError::Decode(detail))
                            }
                        }
                    }
                    Rung::Fallback => {
                        let Some(fallback) = fallback else {
                            debug_assert!(false, "fallback rung runs once");
                            return Ok(None);
                        };
                        Ok(Some(fallback))
                    }
                }
            }
        },
        |error: &DecisionError| matches!(error, DecisionError::Rejected(_)),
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
