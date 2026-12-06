//! Breaker + ladder composition tests (tests-first).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use fluent_llm::decision::{
    DecideRequest, Decision, DecisionBreaker, DecisionCache, DecisionError, DecisionKind,
    DecisionOption, DecisionTransport, LadderInputs, Supervision, decide, ladder_plan,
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

#[test]
fn plan_order_matches_ladder_rungs() {
    let plan = ladder_plan();
    assert!(
        plan.target_names
            .iter()
            .map(String::as_str)
            .eq(["sanitize", "rule", "cache", "model", "fallback"]),
        "unexpected plan names: {:?}",
        plan.target_names
    );
    assert_eq!(plan.order, vec![0, 1, 2, 3, 4]);
}

#[test]
fn dag_rule_accept_short_circuits_model() {
    let calls = Arc::new(AtomicUsize::new(0));
    let factory_calls = Arc::clone(&calls);
    let out = fluent_llm::block_on(decide(
        LadderInputs {
            rule: Some(canned("RULE")),
            cache: &cache(),
            key: "k".to_string(),
            cacheable: true,
            breaker: &breaker(),
            transport: &DecisionTransport::local_only(),
            base_url: "http://127.0.0.1",
            model_name: "m",
            prompt: "hello".to_string(),
            fallback: canned("FALLBACK"),
        },
        Supervision::Unsupervised,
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
fn dag_model_unavailable_falls_to_static_fallback() {
    let out = fluent_llm::block_on(decide(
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
        |_redacted| async { Err::<Decision, _>(DecisionError::Unavailable("down".to_string())) },
    ))
    .expect("fallback wins");
    assert_eq!(out.label, "FALLBACK");
}

#[test]
fn dag_sanitize_refusal_is_terminal() {
    let err = fluent_llm::block_on(decide(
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
        |_redacted| async { Ok::<_, DecisionError>(canned("MODEL")) },
    ))
    .expect_err("remote without opt-in refuses");
    assert!(matches!(err, DecisionError::Rejected(_)));
}

#[test]
fn rule_accept_short_circuits_model() {
    let calls = Arc::new(AtomicUsize::new(0));
    let factory_calls = Arc::clone(&calls);
    let out = fluent_llm::block_on(decide(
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
        |_redacted| {
            let factory_calls = Arc::clone(&factory_calls);
            async move {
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
fn cache_hit_short_circuits_model() {
    let cache = cache();
    fluent_llm::block_on(cache.get_or_decide("k".to_string(), async {
        Ok::<_, DecisionError>(canned("CACHED"))
    }))
    .expect("seed");
    let calls = Arc::new(AtomicUsize::new(0));
    let factory_calls = Arc::clone(&calls);
    let out = fluent_llm::block_on(decide(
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
    use fluent_llm::decision::ModelRung;
    let breaker = DecisionBreaker::new(1, 0).expect("breaker");
    breaker.record_transport_failure();
    let cache = cache();
    let rung = ModelRung {
        cache: &cache,
        key: "k",
        cacheable: true,
        breaker: &breaker,
    };
    // Half-open trial hangs; cancel it via timeout (drops the send).
    let hanging = rung.send(
        |_| async { std::future::pending::<Result<Decision, DecisionError>>().await },
        "prompt".to_string(),
    );
    let canceled = tokio::time::timeout(std::time::Duration::from_millis(50), hanging).await;
    assert!(canceled.is_err(), "send must time out (canceled)");
    // Released, not wedged: a new trial admits immediately.
    assert!(!breaker.is_open(), "canceled trial must release");
    // No penalty: the count still justifies probation (exclusive trial),
    // but the next send succeeds and resets.
    let out = rung
        .send(
            |_| async { Ok::<_, DecisionError>(canned("MODEL")) },
            "prompt".to_string(),
        )
        .await
        .expect("recovered trial sends");
    assert_eq!(out.label, "MODEL");
    // Success reset the count: concurrent admissions no longer exclusive.
    assert!(!breaker.is_open());
}

#[test]
fn model_unavailable_falls_to_static_fallback() {
    let out = fluent_llm::block_on(decide(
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
        |_redacted| async { Err::<Decision, _>(DecisionError::Unavailable("down".to_string())) },
    ))
    .expect("fallback wins");
    assert_eq!(out.label, "FALLBACK");
}

#[test]
fn tripped_breaker_skips_send() {
    let breaker = DecisionBreaker::new(2, 60_000).expect("breaker");
    breaker.record_transport_failure();
    breaker.record_transport_failure();
    assert!(breaker.is_open());
    let calls = Arc::new(AtomicUsize::new(0));
    let factory_calls = Arc::clone(&calls);
    let out = fluent_llm::block_on(decide(
        LadderInputs {
            rule: None,
            cache: &cache(),
            key: "k".to_string(),
            cacheable: true,
            breaker: &breaker,
            transport: &DecisionTransport::local_only(),
            base_url: "http://127.0.0.1",
            model_name: "m",
            prompt: String::new(),
            fallback: canned("FALLBACK"),
        },
        Supervision::Supervised,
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
    let err = fluent_llm::block_on(decide(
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
        |_redacted| async { Err::<Decision, _>(DecisionError::Rejected("HTTP 400".to_string())) },
    ))
    .expect_err("terminal");
    assert!(matches!(err, DecisionError::Rejected(_)));
}

/// Outcome table, both modes: `Unavailable` (and a tripped breaker)
/// falls through to the static fallback; `Rejected`/`Decode` are
/// terminal in both drivers; a degraded model win answers but never
/// populates the cache.
#[test]
fn outcome_table_parity_across_supervisions() {
    for supervision in [Supervision::Unsupervised, Supervision::Supervised] {
        // Unavailable → fallback.
        let out = fluent_llm::block_on(decide(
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
            |_| async { Err::<Decision, _>(DecisionError::Unavailable("down".to_string())) },
        ))
        .expect("fallback wins");
        assert_eq!(
            out.label, "FALLBACK",
            "unavailable falls through ({supervision:?})"
        );

        // Rejected → terminal.
        let err = fluent_llm::block_on(decide(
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
            |_| async { Err::<Decision, _>(DecisionError::Rejected("bad".to_string())) },
        ))
        .expect_err("rejected is terminal");
        assert!(matches!(err, DecisionError::Rejected(_)), "{supervision:?}");

        // Decode is terminal in both drivers: an undecodable model
        // answer never falls through to the static fallback.
        let err = fluent_llm::block_on(decide(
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
            |_| async { Err::<Decision, _>(DecisionError::Decode("garbage".to_string())) },
        ))
        .expect_err("decode is terminal");
        assert!(matches!(err, DecisionError::Decode(_)), "{supervision:?}");

        // Degraded win answers but never populates the cache.
        let degraded_cache = cache();
        let mut degraded = canned("MODEL");
        degraded.degraded = true;
        let out = fluent_llm::block_on(decide(
            LadderInputs {
                rule: None,
                cache: &degraded_cache,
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
            |_| {
                let degraded = degraded.clone();
                async move { Ok::<_, DecisionError>(degraded) }
            },
        ))
        .expect("degraded answers");
        assert_eq!(out.label, "MODEL", "{supervision:?}");
        assert!(out.degraded, "{supervision:?}");
        assert_eq!(
            degraded_cache.len(),
            0,
            "degraded never populates ({supervision:?})"
        );
    }
}

#[test]
fn permanent_rejection_neither_trips_nor_retries_control() {
    let breaker = breaker();
    let calls = Arc::new(AtomicUsize::new(0));
    let factory_calls = Arc::clone(&calls);
    for _ in 0..5 {
        let factory_calls = Arc::clone(&factory_calls);
        let _ = fluent_llm::block_on(decide(
            LadderInputs {
                rule: None,
                cache: &cache(),
                key: "k".to_string(),
                cacheable: true,
                breaker: &breaker,
                transport: &DecisionTransport::local_only(),
                base_url: "http://127.0.0.1",
                model_name: "m",
                prompt: String::new(),
                fallback: canned("FALLBACK"),
            },
            Supervision::Supervised,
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
        let out = fluent_llm::block_on(decide(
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
fn supervised_plan_alias_matches_canonical() {
    #[allow(deprecated)]
    let alias = fluent_llm::decision::supervised_ladder_plan();
    let canonical = fluent_llm::decision::ladder_plan();
    assert_eq!(alias.order, canonical.order);
    assert_eq!(alias.target_names, canonical.target_names);
}

/// M11 replacement proof: every legacy ladder delegate resolves
/// identically to the canonical `decide` entry on the same inputs, so a
/// future removal (with approval + release boundary) is behavior-safe.
/// Until then the shims stay as thin forwarders.
#[test]
fn legacy_ladder_delegates_match_canonical_outcomes() {
    #[allow(deprecated)]
    use fluent_llm::decision::{
        decide_with_ladder, decide_with_ladder_dag, decide_with_ladder_sanitized,
        decide_with_supervised_ladder,
    };
    #[allow(deprecated)]
    {
        // Rule win, Unavailable fallthrough, and terminal Rejected agree
        // between the unsanitized shim and canonical unsupervised decide
        // (empty prompt over loopback sanitizes byte-identically).
        let run_pair = |rule: Option<Decision>| {
            let legacy = fluent_llm::block_on(decide_with_ladder(
                rule.clone(),
                &cache(),
                "k".to_string(),
                true,
                &breaker(),
                || async { Ok::<_, DecisionError>(canned("MODEL")) },
                canned("FALLBACK"),
            ));
            let canonical = fluent_llm::block_on(decide(
                LadderInputs {
                    rule,
                    cache: &cache(),
                    key: "k".to_string(),
                    cacheable: true,
                    breaker: &breaker(),
                    transport: &DecisionTransport::local_only(),
                    base_url: "http://127.0.0.1",
                    model_name: "",
                    prompt: String::new(),
                    fallback: canned("FALLBACK"),
                },
                Supervision::Unsupervised,
                |_| async { Ok::<_, DecisionError>(canned("MODEL")) },
            ));
            match (legacy, canonical) {
                (Ok(a), Ok(b)) => assert_eq!(a.label, b.label),
                (Err(a), Err(b)) => {
                    assert_eq!(std::mem::discriminant(&a), std::mem::discriminant(&b));
                }
                (a, b) => panic!("shim/canonical diverged: {a:?} vs {b:?}"),
            }
        };
        run_pair(Some(canned("RULE")));
        run_pair(None);

        // Sanitized shims agree with canonical supervised decide,
        // including a terminal remote refusal.
        for (transport, base_url, prompt) in [
            (
                DecisionTransport::local_only(),
                "http://127.0.0.1",
                "hello".to_string(),
            ),
            (
                DecisionTransport::local_only(),
                "https://llm.example.invalid",
                "hello".to_string(),
            ),
        ] {
            let legacy = fluent_llm::block_on(decide_with_ladder_sanitized(
                Some(canned("RULE")),
                &cache(),
                "k".to_string(),
                true,
                &breaker(),
                &transport,
                base_url,
                "m",
                prompt.clone(),
                |redacted| async move {
                    assert_eq!(redacted, "hello");
                    Ok::<_, DecisionError>(canned("MODEL"))
                },
                canned("FALLBACK"),
            ));
            let canonical = fluent_llm::block_on(decide(
                LadderInputs {
                    rule: Some(canned("RULE")),
                    cache: &cache(),
                    key: "k".to_string(),
                    cacheable: true,
                    breaker: &breaker(),
                    transport: &transport,
                    base_url,
                    model_name: "m",
                    prompt,
                    fallback: canned("FALLBACK"),
                },
                Supervision::Supervised,
                |redacted| async move {
                    assert_eq!(redacted, "hello");
                    Ok::<_, DecisionError>(canned("MODEL"))
                },
            ));
            match (legacy, canonical) {
                (Ok(a), Ok(b)) => assert_eq!(a.label, b.label),
                (Err(a), Err(b)) => {
                    assert_eq!(std::mem::discriminant(&a), std::mem::discriminant(&b));
                }
                (a, b) => panic!("sanitized shim/canonical diverged: {a:?} vs {b:?}"),
            }
        }

        // DAG and supervised shims delegate to the same canonical core.
        let via_dag = fluent_llm::block_on(decide_with_ladder_dag(
            Some(canned("RULE")),
            &cache(),
            "k".to_string(),
            true,
            &breaker(),
            &DecisionTransport::local_only(),
            "http://127.0.0.1",
            "m",
            "hello".to_string(),
            |_| async { Ok::<_, DecisionError>(canned("MODEL")) },
            canned("FALLBACK"),
        ));
        assert_eq!(via_dag.expect("dag shim").label, "RULE");
        let via_supervised = fluent_llm::block_on(decide_with_supervised_ladder(
            Some(canned("RULE")),
            &cache(),
            "k".to_string(),
            true,
            &breaker(),
            &DecisionTransport::local_only(),
            "http://127.0.0.1",
            "m",
            "hello".to_string(),
            |_| async { Ok::<_, DecisionError>(canned("MODEL")) },
            canned("FALLBACK"),
        ));
        assert_eq!(via_supervised.expect("supervised shim").label, "RULE");
    }
}
/// A cancelled pre-trip send never clears a live half-open trial: the
/// pre-trip guard owns no token, so only the trial owner's cancel
/// releases the lock — and then exactly one new trial admits.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pretrip_cancel_keeps_half_open_trial_exclusive() {
    use fluent_llm::decision::ModelRung;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};
    fn noop_waker() -> Waker {
        fn clone(_: *const ()) -> RawWaker {
            RawWaker::new(std::ptr::null(), &VTABLE)
        }
        fn noop(_: *const ()) {}
        static VTABLE: RawWakerVTable = RawWakerVTable::new(clone, noop, noop, noop);
        unsafe { Waker::from_raw(RawWaker::new(std::ptr::null(), &VTABLE)) }
    }
    fn poll_once<F: Future>(fut: Pin<&mut F>) -> Poll<F::Output> {
        let waker = noop_waker();
        let mut cx = Context::from_waker(&waker);
        fut.poll(&mut cx)
    }
    let breaker = DecisionBreaker::new(2, 0).expect("breaker");
    let cache = cache();
    let rung = ModelRung {
        cache: &cache,
        key: "k",
        cacheable: false,
        breaker: &breaker,
    };
    // Pre-trip send: admitted while closed (tokenless), hangs in flight.
    let entered0 = std::sync::Arc::new(AtomicBool::new(false));
    let entered0_factory = std::sync::Arc::clone(&entered0);
    let mut pretrip = Box::pin(rung.send(
        move |_| {
            let entered0_factory = std::sync::Arc::clone(&entered0_factory);
            async move {
                entered0_factory.store(true, Ordering::SeqCst);
                std::future::pending::<Result<Decision, DecisionError>>().await
            }
        },
        "prompt".to_string(),
    ));
    for _ in 0..1000 {
        assert!(poll_once(pretrip.as_mut()).is_pending());
        if entered0.load(Ordering::SeqCst) {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(entered0.load(Ordering::SeqCst), "pre-trip send acquires");
    // Trip while the pre-trip send is parked.
    breaker.record_transport_failure();
    breaker.record_transport_failure();
    // Half-open trial: hangs too, holding the single-probe lock.
    let entered1 = std::sync::Arc::new(AtomicBool::new(false));
    let entered1_factory = std::sync::Arc::clone(&entered1);
    let mut trial = Box::pin(rung.send(
        move |_| {
            let entered1_factory = std::sync::Arc::clone(&entered1_factory);
            async move {
                entered1_factory.store(true, Ordering::SeqCst);
                std::future::pending::<Result<Decision, DecisionError>>().await
            }
        },
        "prompt".to_string(),
    ));
    for _ in 0..1000 {
        assert!(poll_once(trial.as_mut()).is_pending());
        if entered1.load(Ordering::SeqCst) {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(entered1.load(Ordering::SeqCst), "half-open trial acquires");
    assert!(breaker.is_open(), "trial in flight reads open");
    // Cancel the pre-trip send: the live trial must stay exclusive.
    drop(pretrip);
    assert!(
        breaker.is_open(),
        "pre-trip cancel must not release the trial"
    );
    assert!(
        breaker.check().is_err(),
        "no concurrent probe while trial lives"
    );
    // Cancel the actual trial: exactly one new trial admits.
    drop(trial);
    assert!(
        breaker.check().is_ok(),
        "released trial admits one successor"
    );
    assert!(breaker.check().is_err(), "successor trial is exclusive");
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
        redacted: false,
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
    let out = fluent_llm::block_on(decide_batch_with_ladder(
        &rules, &cache, &breaker, backend.as_ref(), requests,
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
        redacted: false,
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
    let out = fluent_llm::block_on(decide_batch_with_ladder(
        &[None, None],
        &cache,
        &breaker,
        backend.as_ref(),
        vec![req("cached-row"), req("miss")],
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
        redacted: false,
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
        fluent_llm::block_on(decide_batch_with_ladder(
            &[None],
            &cache,
            &breaker,
            &backend,
            vec![req],
        ))
    }));
    assert!(outcome.is_err(), "backend panic propagates");
    assert!(
        breaker.acquire_trial().is_ok(),
        "dropped trial releases the next admission"
    );
}
