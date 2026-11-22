//! Ladder composition: sanitize → deterministic rule → cache → model → static fallback.
//!
//! Single entry point: [`decide`] with a [`Supervision`] policy. The
//! unsupervised path walks the canonical async
//! [`first_accept_in_order`](fluent_wvr::ladder::first_accept_in_order)
//! over [`Rung::walk`](crate::decision::rungs::Rung::walk) (plan-ordered,
//! never a hard-coded array); the supervised path runs the phased
//! supervised waves. Both send the model rung through the shared
//! [`ModelRung::send`](crate::decision::rungs::ModelRung::send), so
//! breaker/cache/record semantics live in one function.
//!
//! `Ok(Some)` wins, `Ok(None)` skips, `Err` continues unless the stop
//! predicate says terminal. `Unavailable` is a skip-to-fallback signal,
//! never a label; only `Rejected` is terminal — including a sanitize
//! refusal, which gates before the rule rung.

use std::future::Future;

use crate::decision::dag::ladder_plan;
use crate::decision::rungs::{LadderInputs, ModelRung, Rung, Supervision};
use crate::decision::{Decision, DecisionBreaker, DecisionCache, DecisionError, DecisionTransport};

/// Run the full chain under `supervision`.
///
/// `model` is a lazy factory so a rule/cache win never constructs the
/// send future. A model success populates `cache` under `key` when
/// `cacheable`.
///
/// ```rust
/// use fluent_llm::client::block_on;
/// use fluent_llm::decision::{decide, LadderInputs, Supervision, Decision, DecisionBreaker, DecisionCache, DecisionError, DecisionTransport};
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
///     Supervision::Supervised,
///     |redacted| async move {
///         assert_eq!(redacted, "hello");
///         Err::<Decision, _>(DecisionError::Unavailable("down".to_string()))
///     },
/// ))
/// .expect("ladder");
/// assert_eq!(out.label, "RULE");
/// ```
pub async fn decide<MF, Fut>(
    inputs: LadderInputs<'_>,
    supervision: Supervision,
    model: MF,
) -> Result<Decision, DecisionError>
where
    MF: FnOnce(String) -> Fut + Send,
    Fut: Future<Output = Result<Decision, DecisionError>> + Send,
{
    match supervision {
        Supervision::Unsupervised => decide_unsupervised(inputs, model).await,
        Supervision::Supervised => super::supervised_ladder::decide_supervised(inputs, model).await,
    }
}

/// Unsupervised walk: the canonical async `first_accept_in_order` over
/// [`Rung::walk`] — any rung reorder must go through
/// `decision::dag::ladder_plan` (single home for the chain topology).
async fn decide_unsupervised<MF, Fut>(
    inputs: LadderInputs<'_>,
    model: MF,
) -> Result<Decision, DecisionError>
where
    MF: FnOnce(String) -> Fut + Send,
    Fut: Future<Output = Result<Decision, DecisionError>> + Send,
{
    // The walk order rides the DAG plan: positions resolve through
    // `ExecutionPlan::order`, so this asserts the resolved rung walk,
    // not a parallel hard-coded array.
    let plan = ladder_plan();
    debug_assert!(
        Rung::walk(&plan).eq([
            Rung::Sanitize,
            Rung::Rule,
            Rung::Cache,
            Rung::Model,
            Rung::Fallback
        ]),
        "ladder walk order drifted from ExecutionPlan",
    );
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
    let model_rung = ModelRung {
        cache,
        key: cache_key,
        cacheable,
        breaker,
    };
    let outcome = fluent_wvr::ladder::first_accept_in_order(
        Rung::walk(&plan),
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
                        let Some(factory) = factory else {
                            debug_assert!(false, "model rung runs once");
                            return Ok(None);
                        };
                        let Some(text) = send_text else {
                            debug_assert!(false, "sanitize rung must run before model");
                            return Ok(None);
                        };
                        model_rung.send(factory, text).await.map(Some)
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

/// Run the full chain with a sanitize rung first (local-only delegate;
/// canonical path is [`decide`] with [`Supervision::Supervised`]).
///
/// Backward-compatible shim: local-only transport over loopback always
/// passes prompts through byte-identical, so the sanitize rung below is
/// a no-op skip and the walk matches the pre-sanitize behavior exactly.
/// New code must call [`decide`] directly; this shim exists for external
/// callers and doctests only.
#[deprecated(note = "use `decide()` with `Supervision::Unsupervised`")]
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
    let transport = DecisionTransport::local_only();
    decide(
        LadderInputs {
            rule,
            cache,
            key,
            cacheable,
            breaker,
            transport: &transport,
            base_url: "http://127.0.0.1",
            model_name: "",
            prompt: String::new(),
            fallback,
        },
        Supervision::Unsupervised,
        |_redacted: String| model(),
    )
    .await
}

/// Run the full chain with a sanitize rung first.
///
/// `transport`/`base_url`/`model_name` gate `prompt` before any other rung:
/// the redacted text feeds the model factory, and a refusal (`Rejected`)
/// is terminal — the walk never reaches rule, cache, model, or fallback.
/// On success the sanitize rung skips with the redacted prompt stashed for
/// the model rung; rule/cache/fallback behave as in [`decide`].
///
/// Prefer [`decide`] with [`Supervision::Supervised`]; this shim keeps the
/// historical signature compiling for external callers.
#[deprecated(note = "use `decide()` with `Supervision::Supervised`")]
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
    decide(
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
        Supervision::Supervised,
        model,
    )
    .await
}
