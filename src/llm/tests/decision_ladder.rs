//! Breaker + ladder composition tests (tests-first).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use fluent_llm::decision::{
    DecideRequest, Decision, DecisionBreaker, DecisionCache, DecisionError, DecisionKind,
    DecisionOption, DecisionTransport, LadderInputs, decide,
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

fn breaker() -> DecisionBreaker {
    DecisionBreaker::new(3, 60_000).expect("breaker")
}

fn cache() -> DecisionCache {
    DecisionCache::try_new(16).expect("capacity")
}

fn inputs<'a>(
    rule: Option<Decision>,
    cache: &'a DecisionCache,
    breaker: &'a DecisionBreaker,
    transport: &'a DecisionTransport,
    base_url: &'a str,
    prompt: &str,
    fallback: Decision,
) -> LadderInputs<'a> {
    LadderInputs {
        rule,
        cache,
        key: "k".to_string(),
        cacheable: true,
        breaker,
        transport,
        base_url,
        model_name: "m",
        prompt: prompt.to_string(),
        fallback,
    }
}

#[test]
fn rule_accept_short_circuits_model() {
    let calls = Arc::new(AtomicUsize::new(0));
    let factory_calls = Arc::clone(&calls);
    let out = fluent_llm::client::block_on(decide(
        inputs(
            Some(canned("RULE")),
            &cache(),
            &breaker(),
            &DecisionTransport::local_only(),
            "http://127.0.0.1",
            "hello",
            canned("FALLBACK"),
        ),
        |redacted| {
            let factory_calls = Arc::clone(&factory_calls);
            async move {
                assert_eq!(redacted, "hello");
                factory_calls.fetch_add(1, Ordering::SeqCst);
                Ok::<_, DecisionError>(canned("MODEL"))
            }
        },
    ))
    .expect("ladder");
    assert_eq!(out.label, "RULE");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn model_unavailable_falls_to_static_fallback() {
    let out = fluent_llm::client::block_on(decide(
        inputs(
            None,
            &cache(),
            &breaker(),
            &DecisionTransport::local_only(),
            "http://127.0.0.1",
            "hello",
            canned("FALLBACK"),
        ),
        |_redacted| async { Err::<Decision, _>(DecisionError::Unavailable("down".to_string())) },
    ))
    .expect("fallback wins");
    assert_eq!(out.label, "FALLBACK");
}

#[test]
fn sanitize_refusal_is_terminal() {
    let err = fluent_llm::client::block_on(decide(
        inputs(
            None,
            &cache(),
            &breaker(),
            &DecisionTransport::local_only(),
            "https://llm.example.invalid",
            "hello",
            canned("FALLBACK"),
        ),
        |_redacted| async { Ok::<_, DecisionError>(canned("MODEL")) },
    ))
    .expect_err("remote without opt-in refuses");
    assert!(matches!(err, DecisionError::Rejected(_)));
}

#[test]
fn model_factory_receives_redacted_text() {
    let transport =
        DecisionTransport::local_only().with_redact(fluent_llm::decision::anonymize_hook());
    let out = fluent_llm::client::block_on(decide(
        inputs(
            None,
            &cache(),
            &breaker(),
            &transport,
            "http://127.0.0.1",
            "call 10.0.0.1",
            canned("FALLBACK"),
        ),
        |redacted| async move {
            assert_eq!(redacted, "call [IP_ADDRESS]");
            Ok::<_, DecisionError>(canned("MODEL"))
        },
    ))
    .expect("ladder");
    assert_eq!(out.label, "MODEL");
}

#[test]
fn cache_hit_short_circuits_model() {
    let cache = cache();
    fluent_llm::client::block_on(cache.get_or_decide("k".to_string(), async {
        Ok::<_, DecisionError>(canned("CACHED"))
    }))
    .expect("seed");
    let calls = Arc::new(AtomicUsize::new(0));
    let factory_calls = Arc::clone(&calls);
    let out = fluent_llm::client::block_on(decide(
        inputs(
            None,
            &cache,
            &breaker(),
            &DecisionTransport::local_only(),
            "http://127.0.0.1",
            "hello",
            canned("FALLBACK"),
        ),
        |_redacted| {
            let factory_calls = Arc::clone(&factory_calls);
            async move {
                factory_calls.fetch_add(1, Ordering::SeqCst);
                Ok::<_, DecisionError>(canned("MODEL"))
            }
        },
    ))
    .expect("ladder");
    assert_eq!(out.label, "CACHED");
    assert!(out.cached);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

/// A canceled half-open trial releases without counting a failure: the
/// next admission is again exactly one trial, never a wedged breaker
/// and never a penalty. The send future is dropped mid-flight (timeout);
/// the guard's drop clears the trial while the count stands.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn canceled_half_open_trial_recovers_without_penalty() {
    let breaker = DecisionBreaker::new(1, 0).expect("breaker");
    breaker.record_transport_failure();
    let cache = cache();
    let transport = DecisionTransport::local_only();
    // Half-open trial hangs; cancel it via timeout (drops the send).
    let hanging = decide(
        inputs(
            None,
            &cache,
            &breaker,
            &transport,
            "http://127.0.0.1",
            "hello",
            canned("FALLBACK"),
        ),
        |_| async { std::future::pending::<Result<Decision, DecisionError>>().await },
    );
    let canceled = tokio::time::timeout(std::time::Duration::from_millis(50), hanging).await;
    assert!(canceled.is_err(), "send must time out (canceled)");
    // Released, not wedged: a new trial admits immediately.
    assert!(!breaker.is_open(), "canceled trial must release");
    // No penalty: the next send succeeds and resets.
    let out = decide(
        inputs(
            None,
            &cache,
            &breaker,
            &transport,
            "http://127.0.0.1",
            "hello",
            canned("FALLBACK"),
        ),
        |_| async { Ok::<_, DecisionError>(canned("MODEL")) },
    )
    .await
    .expect("recovered trial sends");
    assert_eq!(out.label, "MODEL");
    // Success reset the count: concurrent admissions no longer exclusive.
    assert!(!breaker.is_open());
}

#[test]
fn tripped_breaker_skips_send() {
    let breaker = DecisionBreaker::new(2, 60_000).expect("breaker");
    breaker.record_transport_failure();
    breaker.record_transport_failure();
    assert!(breaker.is_open());
    let calls = Arc::new(AtomicUsize::new(0));
    let factory_calls = Arc::clone(&calls);
    let out = fluent_llm::client::block_on(decide(
        inputs(
            None,
            &cache(),
            &breaker,
            &DecisionTransport::local_only(),
            "http://127.0.0.1",
            "hello",
            canned("FALLBACK"),
        ),
        |_redacted| {
            let factory_calls = Arc::clone(&factory_calls);
            async move {
                factory_calls.fetch_add(1, Ordering::SeqCst);
                Ok::<_, DecisionError>(canned("MODEL"))
            }
        },
    ))
    .expect("fallback wins");
    assert_eq!(out.label, "FALLBACK");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn terminal_reject_stops_walk_while_transient_continues() {
    let err = fluent_llm::client::block_on(decide(
        inputs(
            None,
            &cache(),
            &breaker(),
            &DecisionTransport::local_only(),
            "http://127.0.0.1",
            "hello",
            canned("FALLBACK"),
        ),
        |_redacted| async { Err::<Decision, _>(DecisionError::Rejected("HTTP 400".to_string())) },
    ))
    .expect_err("terminal");
    assert!(matches!(err, DecisionError::Rejected(_)));
}

/// Outcome table: `Unavailable` (and a tripped breaker) falls through to
/// the static fallback; `Rejected`/`Decode` are terminal; a degraded
/// model win answers but never populates the cache.
#[test]
fn outcome_table_unavailable_falls_through() {
    let out = fluent_llm::client::block_on(decide(
        inputs(
            None,
            &cache(),
            &breaker(),
            &DecisionTransport::local_only(),
            "http://127.0.0.1",
            "hello",
            canned("FALLBACK"),
        ),
        |_| async { Err::<Decision, _>(DecisionError::Unavailable("down".to_string())) },
    ))
    .expect("fallback wins");
    assert_eq!(out.label, "FALLBACK");
}

#[test]
fn outcome_table_rejected_and_decode_are_terminal() {
    for error in [
        DecisionError::Rejected("bad".to_string()),
        DecisionError::Decode("garbage".to_string()),
    ] {
        let err = fluent_llm::client::block_on(decide(
            inputs(
                None,
                &cache(),
                &breaker(),
                &DecisionTransport::local_only(),
                "http://127.0.0.1",
                "hello",
                canned("FALLBACK"),
            ),
            |_| {
                let error = error.clone();
                async move { Err::<Decision, _>(error) }
            },
        ))
        .expect_err("terminal error never falls through");
        assert_eq!(std::mem::discriminant(&err), std::mem::discriminant(&error));
    }
}

#[test]
fn outcome_table_degraded_win_answers_without_populating() {
    let degraded_cache = cache();
    let mut degraded = canned("MODEL");
    degraded.degraded = true;
    let out = fluent_llm::client::block_on(decide(
        inputs(
            None,
            &degraded_cache,
            &breaker(),
            &DecisionTransport::local_only(),
            "http://127.0.0.1",
            "hello",
            canned("FALLBACK"),
        ),
        |_| {
            let degraded = degraded.clone();
            async move { Ok::<_, DecisionError>(degraded) }
        },
    ))
    .expect("degraded answers");
    assert_eq!(out.label, "MODEL");
    assert!(out.degraded);
    assert_eq!(degraded_cache.len(), 0, "degraded never populates");
}

#[test]
fn permanent_rejection_neither_trips_nor_retries_control() {
    let breaker = breaker();
    let calls = Arc::new(AtomicUsize::new(0));
    let factory_calls = Arc::clone(&calls);
    for _ in 0..5 {
        let factory_calls = Arc::clone(&factory_calls);
        let _ = fluent_llm::client::block_on(decide(
            inputs(
                None,
                &cache(),
                &breaker,
                &DecisionTransport::local_only(),
                "http://127.0.0.1",
                "hello",
                canned("FALLBACK"),
            ),
            |_redacted| {
                let factory_calls = Arc::clone(&factory_calls);
                async move {
                    factory_calls.fetch_add(1, Ordering::SeqCst);
                    Err::<Decision, _>(DecisionError::Rejected("HTTP 400".to_string()))
                }
            },
        ));
    }
    // One call per walk (no ladder-level retry) and no trip (endpoint alive).
    assert_eq!(calls.load(Ordering::SeqCst), 5);
    assert!(!breaker.is_open());
}

#[test]
fn breaker_cooldown_closes_and_success_resets() {
    let breaker = DecisionBreaker::new(1, 50).expect("breaker");
    breaker.record_transport_failure();
    assert!(breaker.is_open());
    std::thread::sleep(std::time::Duration::from_millis(60));
    assert!(!breaker.is_open());
    breaker.record_transport_failure();
    breaker.record_success();
    assert!(!breaker.is_open());
}

#[test]
fn degraded_model_success_never_cached() {
    use fluent_llm::decision::decode_choice;
    let cache = cache();
    let calls = Arc::new(AtomicUsize::new(0));
    let factory_calls = Arc::clone(&calls);
    let run = || {
        let factory_calls = Arc::clone(&factory_calls);
        move |_redacted: String| {
            let factory_calls = Arc::clone(&factory_calls);
            async move {
                factory_calls.fetch_add(1, Ordering::SeqCst);
                decode_choice(
                    &serde_json::json!({
                        "choices": [{"message": {"role": "assistant", "content": "B"}}]
                    }),
                    &["A", "B"],
                    "m",
                    1,
                )
            }
        }
    };
    for _ in 0..2 {
        let out = fluent_llm::client::block_on(decide(
            inputs(
                None,
                &cache,
                &breaker(),
                &DecisionTransport::local_only(),
                "http://127.0.0.1",
                "hello",
                canned("FALLBACK"),
            ),
            run(),
        ))
        .expect("ladder");
        assert_eq!(out.label, "B");
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "degraded success must not populate the cache"
    );
}

#[test]
fn breaker_trips_on_transport_failures_only() {
    let breaker = DecisionBreaker::new(2, 60_000).expect("breaker");
    breaker.record_transport_failure();
    assert!(!breaker.is_open());
    breaker.record_transport_failure();
    assert!(breaker.is_open());
    // Permanent and decode outcomes reset without tripping.
    let fresh = DecisionBreaker::new(2, 60_000).expect("breaker");
    fresh.record_permanent();
    fresh.record_permanent();
    assert!(!fresh.is_open());
}

#[test]
fn choice_boundary_fires_at_exact_threshold() {
    use fluent_llm::decision::{ThresholdSet, Verdict, decide_verdict};
    let edge = Decision::from_distribution(
        "B",
        vec![("B".to_string(), 0.9), ("A".to_string(), 0.1)],
        "m".to_string(),
        1,
        0,
        false,
    )
    .expect("edge");
    assert_eq!(
        decide_verdict(
            &edge,
            &ThresholdSet {
                act: 0.9,
                review: 0.7
            }
        ),
        Verdict::Act
    );
}

#[test]
fn breaker_half_open_admits_one_trial() {
    let breaker = DecisionBreaker::new(1, 50).expect("breaker");
    breaker.record_transport_failure();
    assert!(breaker.is_open());
    std::thread::sleep(std::time::Duration::from_millis(60));
    assert!(breaker.check().is_ok(), "expired breaker admits one trial");
    assert!(
        breaker.check().is_err(),
        "concurrent calls wait out the trial"
    );
    breaker.record_success();
    assert!(breaker.check().is_ok(), "success closes the breaker");
}

#[test]
fn failed_trial_reopens() {
    let breaker = DecisionBreaker::new(1, 50).expect("breaker");
    breaker.record_transport_failure();
    std::thread::sleep(std::time::Duration::from_millis(60));
    assert!(breaker.check().is_ok());
    breaker.record_transport_failure();
    assert!(breaker.is_open());
}

#[tokio::test(start_paused = true)]
async fn breaker_cooldown_deterministic_with_virtual_time() {
    // Injected clock: cooldown expiry by advancing virtual time, no sleeps.
    use fluent_concurrency::runtime::test::TestRuntime;
    let runtime: Arc<dyn fluent_wvr::WvrRuntime> =
        Arc::new(TestRuntime::new(tokio::runtime::Handle::current(), 0x5eed));
    let breaker = DecisionBreaker::with_runtime(1, 60_000, runtime).expect("breaker");
    breaker.record_transport_failure();
    assert!(breaker.is_open());
    tokio::time::advance(std::time::Duration::from_secs(59)).await;
    assert!(breaker.is_open(), "cooldown not yet expired");
    tokio::time::advance(std::time::Duration::from_secs(2)).await;
    assert!(!breaker.is_open(), "cooldown expired by virtual time");
    assert!(breaker.check().is_ok(), "expired breaker admits one trial");
}

#[test]
fn batch_ladder_resolves_mixed_rows_with_one_backend_call() {
    use fluent_llm::decision::{
        BatchRung, DecisionBreaker, DecisionCache, ScriptedDecideBackend, decide_batch_with_ladder,
    };
    let backend = Arc::new(ScriptedDecideBackend::canned(canned("JUDGED")));
    let probe = Arc::clone(&backend);
    let cache = DecisionCache::try_new(16).expect("capacity");
    let mut cached = canned("CACHED");
    cached.cached = true;
    cache.insert("cached-row".to_string(), canned("CACHED"));
    let breaker = DecisionBreaker::new(3, 60_000).expect("breaker");
    let req = |qid: &str| DecideRequest {
        instructions: String::new(),
        redacted_policy: None,
        prompt: "p".to_string(),
        state: "st".to_string(),
        question: "q?".to_string(),
        question_id: qid.to_string(),
        options: vec![DecisionOption {
            label: "JUDGED".to_string(),
            description: String::new(),
        }],
        kind: DecisionKind::Choice,
        version: 1,
        timeout: std::time::Duration::from_secs(2),
        model: "m".to_string(),
    };
    let rules = vec![Some(canned("RULE")), None, None, None];
    let requests = vec![req(""), req("cached-row"), req("judged-row"), req("other")];
    let keys = [
        None,
        Some("cached-row".to_string()),
        Some("judged-row".to_string()),
        Some("other".to_string()),
    ];
    let out = fluent_llm::client::block_on(decide_batch_with_ladder(
        &rules,
        &cache,
        &breaker,
        backend.as_ref(),
        requests,
        &keys,
    ));
    assert_eq!(out.len(), 4);
    assert!(matches!(out[0].rung, BatchRung::Rule));
    assert_eq!(out[0].decision.as_ref().expect("rule").label, "RULE");
    assert!(matches!(out[1].rung, BatchRung::Cache));
    assert!(out[1].decision.as_ref().expect("cache").cached);
    assert!(matches!(out[2].rung, BatchRung::Judged));
    assert_eq!(out[2].decision.as_ref().expect("judged").label, "JUDGED");
    assert!(matches!(out[3].rung, BatchRung::Judged));
    assert_eq!(probe.requests().len(), 2, "only misses dial");
    // Non-degraded judgments populate under their question ids.
    assert!(cache.get("judged-row").is_some());
}

#[test]
fn batch_ladder_open_breaker_serves_cache_and_marks_fallback() {
    use fluent_llm::decision::{
        BatchRung, DecisionBreaker, DecisionCache, ScriptedDecideBackend, decide_batch_with_ladder,
    };
    let backend = Arc::new(ScriptedDecideBackend::canned(canned("JUDGED")));
    let probe = Arc::clone(&backend);
    let cache = DecisionCache::try_new(16).expect("capacity");
    cache.insert("cached-row".to_string(), canned("CACHED"));
    let breaker = DecisionBreaker::new(1, 60_000).expect("breaker");
    breaker.record_transport_failure();
    assert!(breaker.is_open());
    let req = |qid: &str| DecideRequest {
        instructions: String::new(),
        redacted_policy: None,
        prompt: "p".to_string(),
        state: "st".to_string(),
        question: "q?".to_string(),
        question_id: qid.to_string(),
        options: Vec::new(),
        kind: DecisionKind::Noul,
        version: 1,
        timeout: std::time::Duration::from_secs(2),
        model: "m".to_string(),
    };
    let keys = [Some("cached-row".to_string()), Some("miss".to_string())];
    let out = fluent_llm::client::block_on(decide_batch_with_ladder(
        &[None, None],
        &cache,
        &breaker,
        backend.as_ref(),
        vec![req("cached-row"), req("miss")],
        &keys,
    ));
    assert!(matches!(out[0].rung, BatchRung::Cache));
    assert!(out[0].decision.is_some());
    assert!(matches!(out[1].rung, BatchRung::Fallback));
    assert!(out[1].decision.is_none());
    assert_eq!(probe.requests().len(), 0, "open breaker never dials");
}

#[test]
fn batch_ladder_backend_panic_releases_trial() {
    use fluent_llm::decision::{
        DecideBackend, DecideRequest, Decision, DecisionBreaker, DecisionCache, DecisionError,
        decide_batch_with_ladder,
    };
    use std::future::Future;
    use std::pin::Pin;
    struct PanicBackend;
    impl DecideBackend for PanicBackend {
        fn decide(
            &self,
            _request: DecideRequest,
        ) -> Pin<Box<dyn Future<Output = Result<Decision, DecisionError>> + Send + '_>> {
            panic!("backend blew up");
        }
    }
    let backend = PanicBackend;
    let cache = DecisionCache::try_new(16).expect("capacity");
    let breaker = DecisionBreaker::new(3, 60_000).expect("breaker");
    let req = DecideRequest {
        instructions: String::new(),
        redacted_policy: None,
        prompt: "p".to_string(),
        state: "st".to_string(),
        question: "q?".to_string(),
        question_id: "k".to_string(),
        options: Vec::new(),
        kind: DecisionKind::Noul,
        version: 1,
        timeout: std::time::Duration::from_secs(2),
        model: "m".to_string(),
    };
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        fluent_llm::client::block_on(decide_batch_with_ladder(
            &[None],
            &cache,
            &breaker,
            &backend,
            vec![req],
            &[Some("k".to_string())],
        ))
    }));
    assert!(outcome.is_err(), "backend panic propagates");
    assert!(
        breaker.acquire_trial().is_ok(),
        "dropped trial releases the next admission"
    );
}

#[test]
fn batch_ladder_same_question_id_with_distinct_keys_does_not_collide() {
    // Two rows sharing one calibration point (`question_id`) but carrying
    // distinct per-row cache keys must not share a slot — and both outcomes
    // keep the point name for downstream gate checks.
    use fluent_llm::decision::{
        BatchRung, DecisionBreaker, DecisionCache, ScriptedDecideBackend, decide_batch_with_ladder,
    };
    let first = canned("FIRST");
    let second = canned("SECOND");
    let backend = Arc::new(ScriptedDecideBackend::new(vec![Ok(first), Ok(second)]));
    let cache = DecisionCache::try_new(16).expect("capacity");
    let breaker = DecisionBreaker::new(3, 60_000).expect("breaker");
    let req = || DecideRequest {
        instructions: String::new(),
        redacted_policy: None,
        prompt: "p".to_string(),
        state: "st".to_string(),
        question: "q?".to_string(),
        question_id: "recall.relevance".to_string(),
        options: vec![DecisionOption {
            label: "FIRST".to_string(),
            description: String::new(),
        }],
        kind: DecisionKind::Choice,
        version: 1,
        timeout: std::time::Duration::from_secs(2),
        model: "m".to_string(),
    };
    let keys = [Some("row-a".to_string()), Some("row-b".to_string())];
    let out = fluent_llm::client::block_on(decide_batch_with_ladder(
        &[None, None],
        &cache,
        &breaker,
        backend.as_ref(),
        vec![req(), req()],
        &keys,
    ));
    assert_eq!(out.len(), 2);
    assert!(matches!(out[0].rung, BatchRung::Judged));
    assert!(matches!(out[1].rung, BatchRung::Judged));
    assert_eq!(out[0].decision.as_ref().expect("row-a").label, "FIRST");
    assert_eq!(out[1].decision.as_ref().expect("row-b").label, "SECOND");
    for outcome in &out {
        assert_eq!(
            outcome.decision.as_ref().expect("judged").question_id,
            "recall.relevance",
            "calibration identity rides the request, not the key"
        );
    }
    // The rows populated under their own keys — a repeat batch hits cache
    // for both without dialing.
    let probe = backend.requests().len();
    let out = fluent_llm::client::block_on(decide_batch_with_ladder(
        &[None, None],
        &cache,
        &breaker,
        backend.as_ref(),
        vec![req(), req()],
        &keys,
    ));
    assert!(out.iter().all(|o| matches!(o.rung, BatchRung::Cache)));
    assert_eq!(backend.requests().len(), probe, "repeat batch never dials");
}
