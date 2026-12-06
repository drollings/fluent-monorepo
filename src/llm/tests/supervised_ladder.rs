//! Parity tests: the supervised ladder agrees with the canonical ladder on
//! every rung outcome (rule-win, unavailable → fallback, degraded never
//! cached, sanitize refusal terminal, cache hit, tripped breaker).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::supervise_pure_pipeline;
use crate::client::block_on;
use crate::decision::{
    Decision, DecisionBreaker, DecisionCache, DecisionError, DecisionTransport, LadderInputs,
    QuestionSpec, Supervision, ThresholdSet, Verdict, decide, ladder_plan,
};

fn canned(label: &str) -> Decision {
    Decision::from_distribution(
        label,
        vec![(label.to_string(), 1.0)],
        "m".to_string(),
        1,
        5,
        false,
    )
    .expect("canned")
}

fn degraded(label: &str) -> Decision {
    Decision {
        degraded: true,
        ..canned(label)
    }
}

fn breaker() -> DecisionBreaker {
    DecisionBreaker::new(3, 60_000).expect("breaker")
}

fn cache() -> DecisionCache {
    DecisionCache::try_new(16).expect("capacity")
}

#[test]
fn plan_matches_canonical_ladder_plan() {
    let supervised = ladder_plan();
    let canonical = ladder_plan();
    assert_eq!(supervised.target_names, canonical.target_names);
    assert_eq!(
        supervised
            .target_names
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["sanitize", "rule", "cache", "model", "fallback"],
    );
    assert_eq!(supervised.order, canonical.order);
}

#[test]
fn rule_win_parity_short_circuits_model() {
    for supervised in [false, true] {
        let calls = Arc::new(AtomicUsize::new(0));
        let factory_calls = Arc::clone(&calls);
        let run = |redacted: String| {
            let factory_calls = Arc::clone(&factory_calls);
            async move {
                assert_eq!(redacted, String::new());
                factory_calls.fetch_add(1, Ordering::SeqCst);
                Ok::<_, DecisionError>(canned("MODEL"))
            }
        };
        let out = if supervised {
            block_on(decide(
                LadderInputs {
                    rule: Some(canned("RULE")),
                    cache: &cache(),
                    key: "k".to_string(),
                    cacheable: true,
                    breaker: &breaker(),
                    transport: &DecisionTransport::local_only(),
                    base_url: "http://127.0.0.1",
                    model_name: "m",
                    prompt: String::new(),
                    fallback: canned("FALLBACK"),
                },
                Supervision::Supervised,
                run,
            ))
        } else {
            block_on(decide(
                LadderInputs {
                    rule: Some(canned("RULE")),
                    cache: &cache(),
                    key: "k".to_string(),
                    cacheable: true,
                    breaker: &breaker(),
                    transport: &DecisionTransport::local_only(),
                    base_url: "http://127.0.0.1",
                    model_name: "m",
                    prompt: String::new(),
                    fallback: canned("FALLBACK"),
                },
                Supervision::Unsupervised,
                run,
            ))
        }
        .expect("ladder");
        assert_eq!(out.label, "RULE");
        assert!(!out.cached);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn unavailable_falls_to_static_fallback_parity() {
    for supervised in [false, true] {
        let run = |_redacted: String| async {
            Err::<Decision, _>(DecisionError::Unavailable("down".to_string()))
        };
        let out = if supervised {
            block_on(decide(
                LadderInputs {
                    rule: None,
                    cache: &cache(),
                    key: "k".to_string(),
                    cacheable: true,
                    breaker: &breaker(),
                    transport: &DecisionTransport::local_only(),
                    base_url: "http://127.0.0.1",
                    model_name: "m",
                    prompt: String::new(),
                    fallback: canned("FALLBACK"),
                },
                Supervision::Supervised,
                run,
            ))
        } else {
            block_on(decide(
                LadderInputs {
                    rule: None,
                    cache: &cache(),
                    key: "k".to_string(),
                    cacheable: true,
                    breaker: &breaker(),
                    transport: &DecisionTransport::local_only(),
                    base_url: "http://127.0.0.1",
                    model_name: "m",
                    prompt: String::new(),
                    fallback: canned("FALLBACK"),
                },
                Supervision::Unsupervised,
                run,
            ))
        }
        .expect("fallback wins");
        assert_eq!(out.label, "FALLBACK");
    }
}

#[test]
fn degraded_success_never_cached_parity() {
    for supervised in [false, true] {
        let cache = cache();
        let calls = Arc::new(AtomicUsize::new(0));
        for _ in 0..2 {
            let factory_calls = Arc::clone(&calls);
            let run = move |_redacted: String| {
                let factory_calls = Arc::clone(&factory_calls);
                async move {
                    factory_calls.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, DecisionError>(degraded("B"))
                }
            };
            let out = if supervised {
                block_on(decide(
                    LadderInputs {
                        rule: None,
                        cache: &cache,
                        key: "k".to_string(),
                        cacheable: true,
                        breaker: &breaker(),
                        transport: &DecisionTransport::local_only(),
                        base_url: "http://127.0.0.1",
                        model_name: "m",
                        prompt: String::new(),
                        fallback: canned("FALLBACK"),
                    },
                    Supervision::Supervised,
                    run,
                ))
            } else {
                block_on(decide(
                    LadderInputs {
                        rule: None,
                        cache: &cache,
                        key: "k".to_string(),
                        cacheable: true,
                        breaker: &breaker(),
                        transport: &DecisionTransport::local_only(),
                        base_url: "http://127.0.0.1",
                        model_name: "m",
                        prompt: String::new(),
                        fallback: canned("FALLBACK"),
                    },
                    Supervision::Unsupervised,
                    run,
                ))
            }
            .expect("ladder");
            assert_eq!(out.label, "B");
            assert!(out.degraded);
        }
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "degraded success must not populate the cache"
        );
        assert!(cache.get("k").is_none());
    }
}

#[test]
fn sanitize_refusal_is_terminal_parity() {
    for supervised in [false, true] {
        let run = |_redacted: String| async { Ok::<_, DecisionError>(canned("MODEL")) };
        let err = if supervised {
            block_on(decide(
                LadderInputs {
                    rule: None,
                    cache: &cache(),
                    key: "k".to_string(),
                    cacheable: true,
                    breaker: &breaker(),
                    transport: &DecisionTransport::local_only(),
                    base_url: "https://llm.example.invalid",
                    model_name: "m",
                    prompt: "hello".to_string(),
                    fallback: canned("FALLBACK"),
                },
                Supervision::Supervised,
                run,
            ))
        } else {
            block_on(decide(
                LadderInputs {
                    rule: None,
                    cache: &cache(),
                    key: "k".to_string(),
                    cacheable: true,
                    breaker: &breaker(),
                    transport: &DecisionTransport::local_only(),
                    base_url: "https://llm.example.invalid",
                    model_name: "m",
                    prompt: "hello".to_string(),
                    fallback: canned("FALLBACK"),
                },
                Supervision::Unsupervised,
                run,
            ))
        }
        .expect_err("remote without opt-in refuses");
        assert!(matches!(err, DecisionError::Rejected(_)));
    }
}

#[test]
fn cache_hit_parity_short_circuits_model() {
    for supervised in [false, true] {
        let cache = cache();
        block_on(cache.get_or_decide("k".to_string(), async {
            Ok::<_, DecisionError>(canned("CACHED"))
        }))
        .expect("seed");
        let calls = Arc::new(AtomicUsize::new(0));
        let factory_calls = Arc::clone(&calls);
        let run = move |_redacted: String| {
            let factory_calls = Arc::clone(&factory_calls);
            async move {
                factory_calls.fetch_add(1, Ordering::SeqCst);
                Ok::<_, DecisionError>(canned("MODEL"))
            }
        };
        let out = if supervised {
            block_on(decide(
                LadderInputs {
                    rule: None,
                    cache: &cache,
                    key: "k".to_string(),
                    cacheable: true,
                    breaker: &breaker(),
                    transport: &DecisionTransport::local_only(),
                    base_url: "http://127.0.0.1",
                    model_name: "m",
                    prompt: String::new(),
                    fallback: canned("FALLBACK"),
                },
                Supervision::Supervised,
                run,
            ))
        } else {
            block_on(decide(
                LadderInputs {
                    rule: None,
                    cache: &cache,
                    key: "k".to_string(),
                    cacheable: true,
                    breaker: &breaker(),
                    transport: &DecisionTransport::local_only(),
                    base_url: "http://127.0.0.1",
                    model_name: "m",
                    prompt: String::new(),
                    fallback: canned("FALLBACK"),
                },
                Supervision::Unsupervised,
                run,
            ))
        }
        .expect("ladder");
        assert_eq!(out.label, "CACHED");
        assert!(out.cached);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn tripped_breaker_skips_send_parity() {
    for supervised in [false, true] {
        let tripped = DecisionBreaker::new(2, 60_000).expect("breaker");
        tripped.record_transport_failure();
        tripped.record_transport_failure();
        assert!(tripped.is_open());
        let calls = Arc::new(AtomicUsize::new(0));
        let factory_calls = Arc::clone(&calls);
        let run = move |_redacted: String| {
            let factory_calls = Arc::clone(&factory_calls);
            async move {
                factory_calls.fetch_add(1, Ordering::SeqCst);
                Ok::<_, DecisionError>(canned("MODEL"))
            }
        };
        let out = if supervised {
            block_on(decide(
                LadderInputs {
                    rule: None,
                    cache: &cache(),
                    key: "k".to_string(),
                    cacheable: true,
                    breaker: &tripped,
                    transport: &DecisionTransport::local_only(),
                    base_url: "http://127.0.0.1",
                    model_name: "m",
                    prompt: String::new(),
                    fallback: canned("FALLBACK"),
                },
                Supervision::Supervised,
                run,
            ))
        } else {
            block_on(decide(
                LadderInputs {
                    rule: None,
                    cache: &cache(),
                    key: "k".to_string(),
                    cacheable: true,
                    breaker: &tripped,
                    transport: &DecisionTransport::local_only(),
                    base_url: "http://127.0.0.1",
                    model_name: "m",
                    prompt: String::new(),
                    fallback: canned("FALLBACK"),
                },
                Supervision::Unsupervised,
                run,
            ))
        }
        .expect("fallback wins");
        assert_eq!(out.label, "FALLBACK");
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn pure_pipeline_supervises_render_decode_policy() {
    let spec = QuestionSpec::new()
        .id("intent".to_string())
        .version(1)
        .kind("choice".to_string())
        .prompt_template("Pick the intent.".to_string())
        .options_csv("A,B".to_string())
        .act_threshold(0.9)
        .review_threshold(0.7)
        .timeout_ms(2000)
        .cacheable(true)
        .build();
    let outcome = block_on(supervise_pure_pipeline(
        spec,
        "STATE".to_string(),
        "Q?".to_string(),
        vec!["A".to_string(), "B".to_string()],
        "m".to_string(),
        1,
        ThresholdSet {
            act: 0.9,
            review: 0.7,
        },
        serde_json::json!({
            "choices": [{
                "message": {"role": "assistant", "content": "B"},
                "logprobs": {"content": [{
                    "token": "B", "logprob": -0.02,
                    "top_logprobs": [
                        {"token": "B", "logprob": -0.02},
                        {"token": "A", "logprob": -4.0}
                    ]
                }]}
            }]
        }),
    ))
    .expect("pure pipeline");
    assert!(outcome.prompt.starts_with("STATE"));
    assert!(outcome.prompt.ends_with("Q?"));
    assert_eq!(outcome.decision.label, "B");
    assert_eq!(outcome.verdict, Verdict::Act);
}

#[test]
fn refused_remote_send_leaves_cache_untouched() {
    let cache = cache();
    let transport = DecisionTransport::local_only();
    let out = block_on(decide(
        LadderInputs {
            rule: None,
            cache: &cache,
            key: "k".to_string(),
            cacheable: true,
            breaker: &breaker(),
            transport: &transport,
            base_url: "https://llm.example.invalid",
            model_name: "m",
            prompt: "hello".to_string(),
            fallback: canned("FALLBACK"),
        },
        Supervision::Supervised,
        |_| async move { Ok::<_, DecisionError>(canned("MODEL")) },
    ));
    assert!(
        matches!(out, Err(DecisionError::Rejected(_))),
        "refused remote send is terminal, got {out:?}"
    );
    assert!(cache.is_empty(), "refused send never touches cache LRU state");
}

#[test]
fn model_decode_is_terminal() {
    for supervision in [Supervision::Unsupervised, Supervision::Supervised] {
        let err = block_on(decide(
            LadderInputs {
                rule: None,
                cache: &cache(),
                key: "k".to_string(),
                cacheable: true,
                breaker: &breaker(),
                transport: &DecisionTransport::local_only(),
                base_url: "http://127.0.0.1",
                model_name: "m",
                prompt: String::new(),
                fallback: canned("FALLBACK"),
            },
            supervision,
            |_| async move { Err::<Decision, _>(DecisionError::Decode("garbage".to_string())) },
        ))
        .expect_err("decode is terminal");
        assert!(
            matches!(err, DecisionError::Decode(_)),
            "{supervision:?}"
        );
    }
}
