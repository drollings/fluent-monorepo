//! Bounded in-process cache tests (tests-first).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use fluent_llm::decision::{CacheKeyInput, Decision, DecisionCache, DecisionError};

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

fn key(state: &str, version: u64, model: &str) -> String {
    CacheKeyInput {
        state: state.to_string(),
        question: "q?".to_string(),
        prompt: "p".to_string(),
        instructions: String::new(),
        question_id: "q".to_string(),
        version,
        model: model.to_string(),
        endpoint: "http://localhost:8080".to_string(),
        extras: serde_json::json!({"max_tokens": 1}),
        think: None,
        redaction_policy: 0,
        fingerprint: None,
        descriptions: Vec::new(),
        kind: fluent_llm::decision::DecisionKind::Choice,
        options: Vec::new(),
    }
    .key()
}

#[test]
fn same_key_hits_and_marks_cached() {
    let cache = DecisionCache::try_new(16).expect("capacity");
    let calls = Arc::new(AtomicUsize::new(0));
    let run = || {
        let calls = Arc::clone(&calls);
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok::<_, DecisionError>(canned("B"))
        }
    };
    let k = key("state", 1, "m");
    let first = fluent_llm::block_on(cache.get_or_decide(k.clone(), run())).expect("first");
    assert!(!first.cached);
    let second = fluent_llm::block_on(cache.get_or_decide(k, run())).expect("second");
    assert!(second.cached);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn version_bump_model_change_miss() {
    let cache = DecisionCache::try_new(16).expect("capacity");
    let calls = Arc::new(AtomicUsize::new(0));
    let decide = |label: &'static str| {
        let calls = Arc::clone(&calls);
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok::<_, DecisionError>(canned(label))
        }
    };
    let _ = fluent_llm::block_on(cache.get_or_decide(key("s", 1, "m"), decide("B")));
    let _ = fluent_llm::block_on(cache.get_or_decide(key("s", 2, "m"), decide("B")));
    let _ = fluent_llm::block_on(cache.get_or_decide(key("s", 1, "other"), decide("B")));
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[test]
fn extras_and_think_flag_change_miss() {
    let extra_v1 = serde_json::json!({"a": 1});
    let key_for = |extras: &serde_json::Value, think: Option<bool>| {
        CacheKeyInput {
            state: "s".to_string(),
            question: "q?".to_string(),
            prompt: "p".to_string(),
            instructions: String::new(),
            question_id: "q".to_string(),
            version: 1,
            model: "m".to_string(),
            endpoint: "http://a".to_string(),
            extras: extras.clone(),
            think,
            redaction_policy: 0,
            fingerprint: None,
            descriptions: Vec::new(),
            kind: fluent_llm::decision::DecisionKind::Choice,
            options: Vec::new(),
        }
        .key()
    };
    let base = key_for(&extra_v1, None);
    let other_extras = key_for(&serde_json::json!({"a": 2}), None);
    let think_on = key_for(&extra_v1, Some(true));
    let same = key_for(&extra_v1, None);
    assert_ne!(base, other_extras);
    assert_ne!(base, think_on);
    assert_eq!(base, same);
}

#[test]
fn key_separates_question_text_framing_and_endpoint() {
    let k = |state: &str, question: &str, endpoint: &str| {
        CacheKeyInput {
            state: state.to_string(),
            question: question.to_string(),
            prompt: "p".to_string(),
            instructions: String::new(),
            question_id: "qid".to_string(),
            version: 1,
            model: "m".to_string(),
            endpoint: endpoint.to_string(),
            extras: serde_json::json!({}),
            think: None,
            redaction_policy: 0,
            fingerprint: None,
            descriptions: Vec::new(),
            kind: fluent_llm::decision::DecisionKind::Choice,
            options: Vec::new(),
        }
        .key()
    };
    // Same state, different questions (the bulk shape) must not collide.
    assert_ne!(
        k("shared", "qq-0?", "http://a"),
        k("shared", "qq-1?", "http://a")
    );
    // Same question, different endpoints must not collide.
    assert_ne!(
        k("shared", "qq-0?", "http://a"),
        k("shared", "qq-0?", "http://b")
    );
    // Framing: "ab"+"c" vs "a"+"bc" must not collide.
    assert_ne!(k("ab", "c", "http://a"), k("a", "bc", "http://a"));
    assert_eq!(
        k("shared", "qq-0?", "http://a"),
        k("shared", "qq-0?", "http://a")
    );
}

#[test]
fn unavailable_never_cached_control() {
    let cache = DecisionCache::try_new(16).expect("capacity");
    let calls = Arc::new(AtomicUsize::new(0));
    for _ in 0..2 {
        let calls = Arc::clone(&calls);
        let err = fluent_llm::block_on(cache.get_or_decide(key("s", 1, "m"), async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Err::<Decision, _>(DecisionError::Unavailable("down".to_string()))
        }))
        .expect_err("unavailable");
        assert!(err.is_unavailable());
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(cache.len(), 0);
}

#[test]
fn decode_errors_never_cached_control() {
    let cache = DecisionCache::try_new(16).expect("capacity");
    for _ in 0..2 {
        let err = fluent_llm::block_on(cache.get_or_decide(key("s", 1, "m"), async {
            Err::<Decision, _>(DecisionError::Decode("garbage".to_string()))
        }))
        .expect_err("decode");
        assert!(matches!(err, DecisionError::Decode(_)));
    }
    assert_eq!(cache.len(), 0);
}

#[test]
fn degraded_ok_never_cached() {
    use fluent_llm::decision::decode_choice;
    let cache = DecisionCache::try_new(16).expect("capacity");
    let calls = Arc::new(AtomicUsize::new(0));
    for _ in 0..2 {
        let calls = Arc::clone(&calls);
        let d = fluent_llm::block_on(cache.get_or_decide(key("s", 1, "m"), async move {
            calls.fetch_add(1, Ordering::SeqCst);
            decode_choice(
                &serde_json::json!({
                    "choices": [{"message": {"role": "assistant", "content": "B"}}]
                }),
                &["A", "B"],
                "m",
                1,
            )
        }))
        .expect("degraded ok");
        assert_eq!(d.label, "B");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(cache.len(), 0);
}

#[test]
fn eviction_bounded_under_flood() {
    let cache = DecisionCache::try_new(2).expect("capacity");
    for i in 0..10 {
        let k = key(&format!("state-{i}"), 1, "m");
        let _ = fluent_llm::block_on(
            cache.get_or_decide(k, async { Ok::<_, DecisionError>(canned("B")) }),
        );
    }
    assert!(cache.len() <= 2, "len={}", cache.len());
    assert_eq!(cache.capacity(), 2);
}

#[test]
fn eviction_bounded_under_concurrent_flood() {
    use std::thread;
    let cache = std::sync::Arc::new(DecisionCache::try_new(8).expect("capacity"));
    thread::scope(|s| {
        for t in 0..8 {
            let cache = std::sync::Arc::clone(&cache);
            s.spawn(move || {
                for i in 0..50 {
                    let k = key(&format!("t{t}-s{i}"), 1, "m");
                    let _ = fluent_llm::block_on(
                        cache.get_or_decide(k, async { Ok::<_, DecisionError>(canned("B")) }),
                    );
                }
            });
        }
    });
    assert!(cache.len() <= 8, "len={}", cache.len());
}

#[test]
fn key_struct_scopes_fingerprint() {
    use fluent_llm::decision::CacheKeyInput;
    let extras = serde_json::json!({"a": 1});
    let input = CacheKeyInput {
        state: "s".to_string(),
        question: "q?".to_string(),
        prompt: "p".to_string(),
        instructions: String::new(),
        question_id: "qid".to_string(),
        version: 1,
        model: "m".to_string(),
        endpoint: "http://a".to_string(),
        extras: extras.clone(),
        think: None,
        redaction_policy: 0,
        fingerprint: None,
        descriptions: Vec::new(),
        kind: fluent_llm::decision::DecisionKind::Choice,
        options: Vec::new(),
    };
    let scoped = CacheKeyInput {
        fingerprint: Some("fp-weights-v2".to_string()),
        ..input.clone()
    };
    let other = CacheKeyInput {
        fingerprint: Some("fp-weights-v3".to_string()),
        ..input.clone()
    };
    assert_ne!(input.key(), scoped.key());
    assert_ne!(scoped.key(), other.key());
}

/// Ballot kind frames the key: the same options under choice vs score
/// are different effective judgments and must never share a slot.
/// Descriptions already frame (labels-only stays byte-identical); kind
/// extends the same rule to the judgment shape.
#[test]
fn key_struct_scopes_kind() {
    use fluent_llm::decision::{CacheKeyInput, DecisionKind};
    let base = || CacheKeyInput {
        state: "s".to_string(),
        question: "q?".to_string(),
        prompt: "p".to_string(),
        instructions: String::new(),
        question_id: "qid".to_string(),
        version: 1,
        model: "m".to_string(),
        endpoint: "http://a".to_string(),
        extras: serde_json::json!({}),
        think: None,
        redaction_policy: 0,
        fingerprint: None,
        descriptions: Vec::new(),
        kind: DecisionKind::Choice,
        options: vec!["A".to_string(), "B".to_string()],
    };
    let choice = base();
    let score = CacheKeyInput {
        kind: DecisionKind::Score,
        ..base()
    };
    let noul = CacheKeyInput {
        kind: DecisionKind::Noul,
        ..base()
    };
    assert_ne!(choice.key(), score.key());
    assert_ne!(choice.key(), noul.key());
    assert_ne!(score.key(), noul.key());
    // Same kind restates the same key (no spurious framing).
    assert_eq!(choice.key(), base().key());
}

/// `cacheable=false` opts out of both reads and writes across the bulk
/// path: misses serve from origin with `cached=false` and never
/// populate, so a second call still sends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cacheable_false_opts_out_of_bulk_cache() {
    use fluent_llm::client::{LlmClient, block_on};
    use fluent_llm::decision::{
        BulkAdmission, BulkCache, BulkPool, Question, QuestionSpec, ScriptedDecideBackend,
        decide_bulk,
    };
    let spec = QuestionSpec::new()
        .id("q".to_string())
        .version(1)
        .kind("choice".to_string())
        .prompt_template("Pick.".to_string())
        .options_csv("A,B".to_string())
        .act_threshold(0.5)
        .review_threshold(0.0)
        .timeout_ms(1000)
        .cacheable(false)
        .build();
    assert!(!spec.cacheable);
    let backend = std::sync::Arc::new(ScriptedDecideBackend::canned(canned("A")));
    let client = LlmClient::deciding("http://127.0.0.1:9", "m", backend);
    let cache = DecisionCache::try_new(16).expect("capacity");
    let questions = [Question {
        spec: &spec,
        state: "st",
        question: "qq?",
    }];
    for _ in 0..2 {
        let out = block_on(decide_bulk(
            &client,
            &questions,
            BulkPool::Ephemeral {
                cap: 2,
                queue_capacity: 4,
            },
            BulkAdmission::FailFast,
            Some(BulkCache::new(&cache, None)),
            None,
        ));
        assert!(!out[0].as_ref().expect("ok").cached, "origin, never cache");
    }
    assert_eq!(cache.len(), 0, "cacheable=false never populates");
}

/// The direct insert path refuses degraded evidence: an uncalibrated
/// prior is usable once, never stored as a result.
#[test]
fn direct_insert_refuses_degraded() {
    let cache = DecisionCache::try_new(16).expect("capacity");
    let mut degraded = canned("B");
    degraded.degraded = true;
    cache.insert("k".to_string(), degraded);
    assert_eq!(cache.len(), 0, "degraded insert refused");
    assert!(cache.get("k").is_none());
    let mut clean = canned("B");
    clean.degraded = false;
    cache.insert("k".to_string(), clean);
    assert_eq!(cache.len(), 1);
    assert!(cache.get("k").is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn simultaneous_miss_coalesces_to_one_load() {
    use std::sync::Arc as StdArc;
    let cache = StdArc::new(DecisionCache::try_new(16).expect("capacity"));
    let calls = StdArc::new(AtomicUsize::new(0));
    let gate = StdArc::new(tokio::sync::Barrier::new(16));
    let mut handles = Vec::new();
    for _ in 0..16 {
        let (cache, calls, gate) = (Arc::clone(&cache), Arc::clone(&calls), Arc::clone(&gate));
        handles.push(tokio::spawn(async move {
            gate.wait().await;
            cache
                .get_or_decide(key("stampede", 1, "m"), async move {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, DecisionError>(canned("B"))
                })
                .await
        }));
    }
    let mut labels = Vec::new();
    for handle in handles {
        labels.push(handle.await.expect("task").expect("decision").label);
    }
    assert!(labels.iter().all(|l| l == "B"));
    assert_eq!(calls.load(Ordering::SeqCst), 1, "one leader loads");
}

async fn slow_load(calls: Arc<AtomicUsize>) -> Result<Decision, DecisionError> {
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    calls.fetch_add(1, Ordering::SeqCst);
    Ok(canned("B"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn canceled_leader_does_not_strand_waiters() {
    let cache = std::sync::Arc::new(DecisionCache::try_new(16).expect("capacity"));
    let calls = std::sync::Arc::new(AtomicUsize::new(0));
    let leader = {
        let (cache, calls) = (Arc::clone(&cache), Arc::clone(&calls));
        tokio::spawn(async move {
            cache
                .get_or_decide(key("s", 1, "m"), slow_load(calls))
                .await
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let waiter = {
        let (cache, calls) = (Arc::clone(&cache), Arc::clone(&calls));
        tokio::spawn(async move {
            cache
                .get_or_decide(key("s", 1, "m"), slow_load(calls))
                .await
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    leader.abort();
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), waiter)
        .await
        .expect("waiter not stranded")
        .expect("task");
    assert_eq!(outcome.expect("decision").label, "B");
    assert_eq!(calls.load(Ordering::SeqCst), 1, "only the waiter loaded");
}

#[test]
fn try_new_rejects_zero_capacity() {
    assert!(DecisionCache::try_new(0).is_err());
    assert!(DecisionCache::try_new(4).is_ok());
}

/// Leader publish wakes waiters on `DecisionCache::get_or_decide`.
/// One slow leader plus several waiters share a single load, plus a raw
/// `Notify` probe showing a `notify_waiters` between future creation and
/// first poll is lost without an armed wait, which the slot path shares.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn cache_publish_wakes_waiter() {
    use std::sync::Arc as StdArc;
    let cache = StdArc::new(DecisionCache::try_new(16).expect("capacity"));
    let calls = StdArc::new(AtomicUsize::new(0));
    let gate = StdArc::new(tokio::sync::Barrier::new(8));
    let mut handles = Vec::new();
    for _ in 0..8 {
        let (cache, calls, gate) = (Arc::clone(&cache), Arc::clone(&calls), Arc::clone(&gate));
        handles.push(tokio::spawn(async move {
            gate.wait().await;
            cache
                .get_or_decide(key("wake", 1, "m"), async move {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, DecisionError>(canned("B"))
                })
                .await
        }));
    }
    for handle in handles {
        let decision = tokio::time::timeout(std::time::Duration::from_secs(5), handle)
            .await
            .expect("waiter not stranded")
            .expect("task")
            .expect("decision");
        assert_eq!(decision.label, "B");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1, "one leader loads");

    let notify = StdArc::new(tokio::sync::Notify::new());
    let pending = notify.notified();
    notify.notify_waiters();
    // A broadcast fired after creation is observed on first poll; this is
    // the guarantee `DecisionCache::get_or_decide` relies on for publish.
    let observed = tokio::time::timeout(std::time::Duration::from_secs(5), pending).await;
    assert!(
        observed.is_ok(),
        "publish after creation must wake the waiter"
    );
}

#[test]
fn decide_all_cached_serves_second_call_without_backend() {
    use fluent_llm::client::{LlmClient, block_on};
    use fluent_llm::decision::{
        BulkAdmission, BulkCache, BulkPool, Question, QuestionSpec, ScriptedDecideBackend,
        decide_bulk,
    };
    let spec = QuestionSpec::new()
        .id("q".to_string())
        .version(1)
        .kind("choice".to_string())
        .prompt_template("Pick.".to_string())
        .options_csv("A,B".to_string())
        .act_threshold(0.5)
        .review_threshold(0.0)
        .timeout_ms(1000)
        .cacheable(true)
        .build();
    let backend = std::sync::Arc::new(ScriptedDecideBackend::canned(
        Decision::from_distribution(
            "A",
            vec![("A".to_string(), 0.9), ("B".to_string(), 0.1)],
            "m".to_string(),
            1,
            0,
            false,
        )
        .expect("canned"),
    ));
    let client = LlmClient::deciding("http://127.0.0.1:9", "m", backend);
    let cache = DecisionCache::try_new(16).expect("capacity");
    let questions = [Question {
        spec: &spec,
        state: "st",
        question: "qq?",
    }];
    let first = block_on(decide_bulk(
        &client,
        &questions,
        BulkPool::Ephemeral {
            cap: 2,
            queue_capacity: 4,
        },
        BulkAdmission::FailFast,
        Some(BulkCache::new(&cache, None)),
        None,
    ));
    assert_eq!(first.len(), 1);
    assert!(first[0].is_ok());
    assert!(!first[0].as_ref().expect("ok").cached);
    // Backend script is exhausted (canned repeats, but probe counts sends):
    // second call must hit without sending (cached=true).
    let second = block_on(decide_bulk(
        &client,
        &questions,
        BulkPool::Ephemeral {
            cap: 2,
            queue_capacity: 4,
        },
        BulkAdmission::FailFast,
        Some(BulkCache::new(&cache, None)),
        None,
    ));
    assert!(second[0].as_ref().expect("ok").cached);
}

#[test]
fn decide_all_cached_never_stores_degraded() {
    use fluent_llm::client::{LlmClient, block_on};
    use fluent_llm::decision::{
        BulkAdmission, BulkCache, BulkPool, Question, QuestionSpec, ScriptedDecideBackend,
        decide_bulk,
    };
    let spec = QuestionSpec::new()
        .id("q".to_string())
        .version(1)
        .kind("choice".to_string())
        .prompt_template("Pick.".to_string())
        .options_csv("A,B".to_string())
        .act_threshold(0.5)
        .review_threshold(0.0)
        .timeout_ms(1000)
        .cacheable(true)
        .build();
    let mut degraded = Decision::from_distribution(
        "A",
        vec![("A".to_string(), 0.9), ("B".to_string(), 0.1)],
        "m".to_string(),
        1,
        0,
        false,
    )
    .expect("canned");
    degraded.degraded = true;
    let backend = std::sync::Arc::new(ScriptedDecideBackend::canned(degraded));
    let client = LlmClient::deciding("http://127.0.0.1:9", "m", backend);
    let cache = DecisionCache::try_new(16).expect("capacity");
    let questions = [Question {
        spec: &spec,
        state: "st",
        question: "qq?",
    }];
    let first = block_on(decide_bulk(
        &client,
        &questions,
        BulkPool::Ephemeral {
            cap: 2,
            queue_capacity: 4,
        },
        BulkAdmission::FailFast,
        Some(BulkCache::new(&cache, None)),
        None,
    ));
    assert!(!first[0].as_ref().expect("ok").cached);
    assert_eq!(cache.len(), 0);
}

/// Presence/count/kind framing is injective: a fingerprint must not alias
/// a description, and equal options under different kinds must not share.
#[test]
fn key_framing_separates_fingerprint_descriptions_and_kind() {
    use fluent_llm::decision::{CacheKeyInput, DecisionKind};
    let base = || CacheKeyInput {
        state: "s".to_string(),
        question: "q?".to_string(),
        prompt: "p".to_string(),
        instructions: String::new(),
        question_id: "qid".to_string(),
        version: 1,
        model: "m".to_string(),
        endpoint: "http://a".to_string(),
        extras: serde_json::json!({}),
        think: None,
        redaction_policy: 0,
        fingerprint: None,
        descriptions: Vec::new(),
        kind: DecisionKind::Choice,
        options: vec!["A".to_string(), "B".to_string()],
    };
    // Fingerprint-vs-description alias: flat framing collides these.
    let with_fp = CacheKeyInput {
        fingerprint: Some("fp".to_string()),
        descriptions: Vec::new(),
        ..base()
    };
    let with_desc = CacheKeyInput {
        fingerprint: None,
        descriptions: vec!["fp".to_string()],
        ..base()
    };
    assert_ne!(with_fp.key(), with_desc.key());
    // Kind boundary: same options under Choice vs Score never share.
    let score = CacheKeyInput {
        kind: DecisionKind::Score,
        ..base()
    };
    let noul = CacheKeyInput {
        kind: DecisionKind::Noul,
        ..base()
    };
    assert_ne!(base().key(), score.key());
    assert_ne!(base().key(), noul.key());
    assert_ne!(score.key(), noul.key());
}

/// The rendered prompt is part of cache identity: a template change with
/// the same id/version must never hit the old prompt's decision.
#[test]
fn key_separates_rendered_prompt() {
    let base = CacheKeyInput {
        state: "s".to_string(),
        question: "q?".to_string(),
        prompt: "s\n\nPick one.".to_string(),
        instructions: String::new(),
        question_id: "q".to_string(),
        version: 1,
        model: "m".to_string(),
        endpoint: "http://a".to_string(),
        extras: serde_json::json!({}),
        think: None,
        redaction_policy: 0,
        fingerprint: None,
        descriptions: Vec::new(),
        kind: fluent_llm::decision::DecisionKind::Choice,
        options: vec!["A".to_string(), "B".to_string()],
    };
    let changed = CacheKeyInput {
        prompt: "s\n\nPick another.".to_string(),
        instructions: String::new(),
        ..base.clone()
    };
    assert_ne!(base.key(), changed.key());
}

fn cache_spec() -> fluent_llm::decision::QuestionSpec {
    fluent_llm::decision::QuestionSpec::new()
        .id("same".to_string())
        .version(1)
        .kind("choice".to_string())
        .prompt_template("Pick.".to_string())
        .options_csv("A,B".to_string())
        .act_threshold(0.9)
        .review_threshold(0.7)
        .timeout_ms(5000)
        .cacheable(true)
        .build()
}

/// Two clients with different sampling extras must not share a cached
/// decision: the key binds the decide-relevant configuration.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bulk_cache_key_binds_extras_and_think() {
    use fluent_llm::client::LlmClient;
    use fluent_llm::decision::{
        BulkAdmission, BulkCache, BulkPool, Question, ScriptedDecideBackend, decide_bulk,
    };
    let backend = Arc::new(ScriptedDecideBackend::new(vec![
        Ok(canned("A")),
        Ok(canned("B")),
    ]));
    let mut first_cfg = fluent_llm::LlmConfig::new()
        .api_url("http://127.0.0.1:9".to_string())
        .model("m".to_string())
        .build();
    first_cfg.extra_body_params = Some(serde_json::json!({"seed": 1}));
    let mut first = LlmClient::with_config(first_cfg);
    first.decider.decide_backend = Some(backend.clone());
    let mut second_cfg = fluent_llm::LlmConfig::new()
        .api_url("http://127.0.0.1:9".to_string())
        .model("m".to_string())
        .build();
    second_cfg.extra_body_params = Some(serde_json::json!({"seed": 2}));
    let mut second = LlmClient::with_config(second_cfg);
    second.decider.decide_backend = Some(backend.clone());

    let spec = cache_spec();
    let q = Question {
        spec: &spec,
        state: "st",
        question: "qq?",
    };
    let cache = DecisionCache::try_new(8).expect("capacity");
    let a = decide_bulk(
        &first,
        &[q],
        BulkPool::Ephemeral {
            cap: 1,
            queue_capacity: 2,
        },
        BulkAdmission::FailFast,
        Some(BulkCache::new(&cache, None)),
        None,
    )
    .await;
    let b = decide_bulk(
        &second,
        &[q],
        BulkPool::Ephemeral {
            cap: 1,
            queue_capacity: 2,
        },
        BulkAdmission::FailFast,
        Some(BulkCache::new(&cache, None)),
        None,
    )
    .await;
    assert_eq!(a[0].as_ref().expect("first").label, "A");
    assert_eq!(b[0].as_ref().expect("second").label, "B");
    assert_eq!(backend.requests().len(), 2, "extras drift must miss");
}

/// A redaction policy changes the model-facing text, so it changes the
/// cache identity even when the raw state and model match.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bulk_cache_key_binds_redaction_policy() {
    use fluent_llm::client::LlmClient;
    use fluent_llm::decision::{
        BulkAdmission, BulkCache, BulkPool, DecisionTransport, Question, ScriptedDecideBackend,
        anonymize_hook, decide_bulk,
    };
    let backend = Arc::new(ScriptedDecideBackend::new(vec![
        Ok(canned("A")),
        Ok(canned("B")),
    ]));
    let mut raw = LlmClient::new("http://127.0.0.1:9", "m");
    raw.decider.decide_backend = Some(backend.clone());
    let mut redacted = LlmClient::new("http://127.0.0.1:9", "m");
    redacted.decider.decide_backend = Some(backend.clone());
    redacted.decider.decision_transport =
        DecisionTransport::local_only().with_redact(anonymize_hook());

    let spec = cache_spec();
    let q = Question {
        spec: &spec,
        state: "server 10.0.0.1",
        question: "qq?",
    };
    let cache = DecisionCache::try_new(8).expect("capacity");
    let a = decide_bulk(
        &raw,
        &[q],
        BulkPool::Ephemeral {
            cap: 1,
            queue_capacity: 2,
        },
        BulkAdmission::FailFast,
        Some(BulkCache::new(&cache, None)),
        None,
    )
    .await;
    let b = decide_bulk(
        &redacted,
        &[q],
        BulkPool::Ephemeral {
            cap: 1,
            queue_capacity: 2,
        },
        BulkAdmission::FailFast,
        Some(BulkCache::new(&cache, None)),
        None,
    )
    .await;
    assert_eq!(a[0].as_ref().expect("raw").label, "A");
    assert_eq!(b[0].as_ref().expect("redacted").label, "B");
    assert_eq!(backend.requests().len(), 2, "redaction drift must miss");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn singleflight_waiter_reports_cached_hit() {
    let cache = Arc::new(DecisionCache::try_new(16).expect("capacity"));
    let gate = Arc::new(tokio::sync::Notify::new());
    let g = Arc::clone(&gate);
    let c = Arc::clone(&cache);
    let leader = tokio::spawn(async move {
        c.get_or_decide("k".to_string(), async move {
            g.notified().await;
            Ok::<_, DecisionError>(canned("B"))
        })
        .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let c2 = Arc::clone(&cache);
    let waiter = tokio::spawn(async move {
        c2.get_or_decide("k".to_string(), async move {
            Ok::<_, DecisionError>(canned("B"))
        })
        .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    gate.notify_waiters();
    let leader = tokio::time::timeout(std::time::Duration::from_secs(5), leader)
        .await
        .expect("no hang")
        .expect("join")
        .expect("leader ok");
    let waiter = tokio::time::timeout(std::time::Duration::from_secs(5), waiter)
        .await
        .expect("no hang")
        .expect("join")
        .expect("waiter ok");
    assert!(!leader.cached, "computing leader is not a hit");
    assert!(waiter.cached, "coalesced waiter reports a hit");
}

/// M6.2 — cache identity separates every axis: pairs sharing one
/// `question_id` while varying exactly one axis at a time key
/// differently, so no cross-axis contamination is representable.
#[test]
fn batch_cache_keys_separate_every_axis() {
    use fluent_llm::decision::{CacheKeyInput, DecisionKind};
    let base = || CacheKeyInput {
        state: "st".to_string(),
        question: "q?".to_string(),
        prompt: "p".to_string(),
        instructions: "i".to_string(),
        question_id: "recall.relevance".to_string(),
        version: 1,
        model: "m".to_string(),
        endpoint: "http://127.0.0.1:9".to_string(),
        extras: serde_json::Value::Null,
        think: None,
        redaction_policy: 0,
        fingerprint: None,
        descriptions: Vec::new(),
        kind: DecisionKind::Choice,
        options: vec!["A".to_string(), "B".to_string()],
    };
    let base_key = base().key();
    // Same question_id throughout: separation must come from content.
    let mut varied = base();
    varied.state = "other state".to_string();
    assert_ne!(varied.key(), base_key, "state separates");
    let mut varied = base();
    varied.question = "other?".to_string();
    assert_ne!(varied.key(), base_key, "question separates");
    let mut varied = base();
    varied.instructions = "other instructions".to_string();
    assert_ne!(varied.key(), base_key, "instructions separate");
    let mut varied = base();
    varied.options = vec!["A".to_string(), "C".to_string()];
    assert_ne!(varied.key(), base_key, "options separate");
    let mut varied = base();
    varied.model = "other-model".to_string();
    assert_ne!(varied.key(), base_key, "model separates");
    let mut varied = base();
    varied.version = 2;
    assert_ne!(varied.key(), base_key, "version separates");
    let mut varied = base();
    varied.redaction_policy = 7;
    assert_ne!(varied.key(), base_key, "redaction policy separates");
    // Identical inputs key identically (no spurious separation).
    assert_eq!(base().key(), base_key, "identical inputs collide");
}

/// M6.2 — the batch ladder never retains degraded or failed rows:
/// only clean judgments populate, so a repeat batch re-dials exactly
/// the degraded/error rows while the clean row serves from cache.
/// 0% cached degraded/error rows, 0% false hits on the clean row.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batch_ladder_never_caches_degraded_or_errors() {
    use fluent_llm::decision::{
        BatchRung, DecideRequest, DecisionBreaker, DecisionCache, DecisionKind, DecisionOption,
        ScriptedDecideBackend, decide_batch_with_ladder,
    };
    use std::time::Duration;
    let req = || DecideRequest {
        instructions: String::new(),
        redacted_policy: None,
        prompt: "p".to_string(),
        state: "st".to_string(),
        question: "q?".to_string(),
        question_id: "recall.relevance".to_string(),
        options: vec![DecisionOption {
            label: "A".to_string(),
            description: String::new(),
        }],
        kind: DecisionKind::Choice,
        version: 1,
        timeout: Duration::from_secs(2),
        model: "m".to_string(),
    };
    let mut degraded = canned("D");
    degraded.degraded = true;
    let mut degraded2 = canned("D2");
    degraded2.degraded = true;
    let backend = Arc::new(ScriptedDecideBackend::new(vec![
        Ok(canned("GOOD")),
        Ok(degraded),
        Err(DecisionError::Unavailable("down".to_string())),
        // Repeat batch dials: the clean row is cached, the other two
        // re-run in miss order (degraded answers once, the error fails).
        Ok(degraded2),
        Err(DecisionError::Unavailable("still down".to_string())),
    ]));
    let cache = DecisionCache::try_new(16).expect("capacity");
    let breaker = DecisionBreaker::new(3, 60_000).expect("breaker");
    let keys = [
        Some("good".to_string()),
        Some("degraded".to_string()),
        Some("error".to_string()),
    ];
    let out = decide_batch_with_ladder(
        &[None, None, None],
        &cache,
        &breaker,
        backend.as_ref(),
        vec![req(), req(), req()],
        &keys,
    )
    .await;
    assert_eq!(out.len(), 3);
    assert!(out.iter().all(|o| matches!(o.rung, BatchRung::Judged)));
    assert_eq!(out[0].decision.as_ref().expect("good").label, "GOOD");
    assert!(out[1].decision.as_ref().expect("degraded").degraded);
    assert!(out[2].decision.is_none(), "error judges nothing");
    // Only the clean judgment populated: 0% degraded/error retention.
    assert!(cache.get("good").is_some());
    assert!(cache.get("degraded").is_none(), "degraded never retained");
    assert!(cache.get("error").is_none(), "errors never retained");
    // Repeat batch: clean row hits cache, degraded/error re-dial.
    let out = decide_batch_with_ladder(
        &[None, None, None],
        &cache,
        &breaker,
        backend.as_ref(),
        vec![req(), req(), req()],
        &keys,
    )
    .await;
    assert!(matches!(out[0].rung, BatchRung::Cache));
    assert_eq!(out[0].decision.as_ref().expect("hit").label, "GOOD");
    assert!(matches!(out[1].rung, BatchRung::Judged));
    assert_eq!(out[1].decision.as_ref().expect("re-judged").label, "D2");
    assert!(matches!(out[2].rung, BatchRung::Judged));
    assert!(out[2].decision.is_none());
    assert_eq!(
        backend.requests().len(),
        5,
        "clean row dials once, degraded/error re-dial"
    );
    assert!(cache.get("degraded").is_none(), "still never retained");
    assert!(cache.get("error").is_none(), "still never retained");
}
