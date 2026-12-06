//! Async decide seam tests over `httpmock` (tests-first).

use fluent_llm::client::LlmClient;
use fluent_llm::decision::{Question, QuestionSpec, ThresholdSet, Verdict};
use fluent_wvr::{WorkContext, WvrWorkUnit};

fn spec() -> QuestionSpec {
    QuestionSpec::new()
        .id("intent".to_string())
        .version(1)
        .kind("choice".to_string())
        .prompt_template("Pick the intent.".to_string())
        .options_csv("A,B,C".to_string())
        .act_threshold(0.9)
        .review_threshold(0.7)
        .timeout_ms(2000)
        .cacheable(true)
        .build()
}

fn choice_b_body() -> serde_json::Value {
    serde_json::json!({
        "id": "cmpl-1", "object": "chat.completion", "created": 0, "model": "m",
        "choices": [{
            "index": 0, "finish_reason": "stop",
            "message": {"role": "assistant", "content": "B"},
            "logprobs": {"content": [{
                "token": "B", "logprob": -0.022,
                "top_logprobs": [
                    {"token": "B", "logprob": -0.022},
                    {"token": " B", "logprob": -3.5},
                    {"token": "A", "logprob": -4.2},
                    {"token": "C", "logprob": -5.1}
                ]
            }]}
        }],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn decide_merges_extras_without_clobbering_model() {
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method("POST")
            .path("/v1/chat/completions")
            .body_contains("\"model\":\"m\"")
            .body_contains("\"logprobs\":true")
            .body_contains("\"max_tokens\":1");
        then.status(200).json_body(choice_b_body());
    });
    let client = LlmClient::new(&server.base_url(), "m");
    let s = spec();
    let q = Question {
        spec: &s,
        state: "the sky is blue",
        question: "which letter?",
    };
    let d = client.decide_async(&q).await.expect("decide");
    assert_eq!(d.label, "B");
    mock.assert_hits(1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn decide_timeout_maps_to_unavailable() {
    let server = httpmock::MockServer::start();
    server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(200)
            .delay(std::time::Duration::from_millis(300))
            .json_body(choice_b_body());
    });
    let mut s = spec();
    s.timeout_ms = 50;
    let client = LlmClient::new(&server.base_url(), "m");
    let q = Question {
        spec: &s,
        state: "st",
        question: "q?",
    };
    let err = client.decide_async(&q).await.expect_err("timeout");
    assert!(err.is_unavailable(), "got {err:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn decide_retryable_statuses_retry_then_unavailable() {
    for status in [429u16, 502, 503, 504] {
        let server = httpmock::MockServer::start();
        let mock = server.mock(|when, then| {
            when.method("POST").path("/v1/chat/completions");
            then.status(status)
                .json_body(serde_json::json!({"error": "busy"}));
        });
        let client = LlmClient::new(&server.base_url(), "m");
        let s = spec();
        let q = Question {
            spec: &s,
            state: "st",
            question: "q?",
        };
        let err = client.decide_async(&q).await.expect_err("must fail");
        assert!(err.is_unavailable(), "status {status}: got {err:?}");
        mock.assert_hits(3);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn decide_hard_reject_does_not_retry() {
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(400).body("bad request");
    });
    let client = LlmClient::new(&server.base_url(), "m");
    let s = spec();
    let q = Question {
        spec: &s,
        state: "st",
        question: "q?",
    };
    let err = client.decide_async(&q).await.expect_err("400");
    assert!(!err.is_unavailable(), "got {err:?}");
    assert!(matches!(
        err,
        fluent_llm::decision::DecisionError::Rejected(_)
    ));
    mock.assert_hits(1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn decide_reasoning_only_never_an_answer() {
    let server = httpmock::MockServer::start();
    server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(200).json_body(serde_json::json!({
            "id": "cmpl-1", "object": "chat.completion", "created": 0, "model": "m",
            "choices": [{
                "index": 0, "finish_reason": "stop",
                "message": {"role": "assistant", "content": "",
                    "reasoning_content": "The user wants B"},
                "logprobs": {"content": [{
                    "token": "The", "logprob": -0.1,
                    "top_logprobs": [{"token": "The", "logprob": -0.1}]
                }]}
            }],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        }));
    });
    let client = LlmClient::new(&server.base_url(), "m");
    let s = spec();
    let q = Question {
        spec: &s,
        state: "st",
        question: "q?",
    };
    let err = client.decide_async(&q).await.expect_err("reasoning-only");
    assert!(matches!(
        err,
        fluent_llm::decision::DecisionError::Decode(_)
    ));
}

#[test]
fn wvr_units_are_pure_sync() {
    // No tokio runtime here: every unit below runs `execute` directly,
    // proving the sync purity contract (no I/O in `execute`).
    let s = spec();
    let render = fluent_llm::decision::RenderQuestionUnit::new(s.clone());
    let mut ctx = WorkContext::default();
    ctx.set("state".to_string(), "STATE".to_string());
    ctx.set("question".to_string(), "Q?".to_string());
    let out = render.execute(&ctx).expect("render");
    let text: String = out.data_ref().expect("typed prompt");
    assert!(text.starts_with("STATE"));
    assert!(text.ends_with("Q?"));

    let decode = fluent_llm::decision::DecodeDecisionUnit::new(
        vec!["A".to_string(), "B".to_string()],
        "m".to_string(),
        1,
    );
    let mut ctx = WorkContext::default();
    ctx.set(
        "raw_response".to_string(),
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
    );
    let out = decode.execute(&ctx).expect("decode");
    let d: fluent_llm::decision::Decision = out.data_ref().expect("typed decision");
    assert_eq!(d.label, "B");

    let policy = fluent_llm::decision::PolicyVerdictUnit::new(ThresholdSet {
        act: 0.9,
        review: 0.7,
    });
    let mut ctx = WorkContext::default();
    ctx.set("decision".to_string(), d);
    let out = policy.execute(&ctx).expect("policy");
    let v: Verdict = out.data_ref().expect("typed verdict");
    assert_eq!(v, Verdict::Act);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn probe_sees_logprobs_when_endpoint_honors_them() {
    let server = httpmock::MockServer::start();
    server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(200).json_body(serde_json::json!({
            "id": "cmpl-1", "object": "chat.completion", "created": 0, "model": "m",
            "choices": [{
                "index": 0, "finish_reason": "stop",
                "message": {"role": "assistant", "content": "A"},
                "logprobs": {"content": [{
                    "token": "A", "logprob": -0.02,
                    "top_logprobs": [
                        {"token": "A", "logprob": -0.02},
                        {"token": "B", "logprob": -4.0}
                    ]
                }]}
            }],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        }));
    });
    let client = LlmClient::new(&server.base_url(), "m");
    let probe = client.probe_decision_support().await.expect("probe");
    assert!(probe.logprobs);
    assert_eq!(probe.top_entries, 2);
    assert!(!probe.reasoning_hijack);
    assert!(!probe.degrades_to_text());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn probe_reports_silent_logprobs_drop() {
    let server = httpmock::MockServer::start();
    server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(200).json_body(serde_json::json!({
            "id": "cmpl-1", "object": "chat.completion", "created": 0, "model": "m",
            "choices": [{
                "index": 0, "finish_reason": "stop",
                "message": {"role": "assistant", "content": "A"},
            }],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        }));
    });
    let client = LlmClient::new(&server.base_url(), "m");
    let probe = client.probe_decision_support().await.expect("probe");
    assert!(!probe.logprobs);
    assert!(probe.degrades_to_text());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn probe_reports_reasoning_hijack() {
    let server = httpmock::MockServer::start();
    server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(200).json_body(serde_json::json!({
            "id": "cmpl-1", "object": "chat.completion", "created": 0, "model": "m",
            "choices": [{
                "index": 0, "finish_reason": "stop",
                "message": {"role": "assistant", "content": "",
                    "reasoning_content": "thinking"},
            }],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        }));
    });
    let client = LlmClient::new(&server.base_url(), "m");
    let probe = client.probe_decision_support().await.expect("probe");
    assert!(probe.reasoning_hijack);
    assert!(probe.degrades_to_text());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn redirect_to_remote_is_an_error_not_a_follow() {
    // The shared client never follows redirects: a loopback 302 pointing
    // remote must surface as a terminal rejection, never a dial-out.
    let server = httpmock::MockServer::start();
    server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(302).header(
            "Location",
            "https://llm.example.invalid/v1/chat/completions",
        );
    });
    let client = LlmClient::new(&server.base_url(), "m");
    let err = client
        .probe_decision_support()
        .await
        .expect_err("redirect is an error");
    assert!(matches!(
        err,
        fluent_llm::decision::DecisionError::Rejected(_)
    ));
}

#[test]
fn decision_error_retry_taxonomy_pins_control_groups() {
    // Retry-policy unit for the ladder: only `Unavailable` (transport
    // failure — timeout, refused, 5xx) may retry. Permanent `Rejected`
    // (4xx) and `Decode` failures are the control group that must never
    // retry — retrying them would amplify a bad request or a poisoned
    // payload instead of fixing it. End-to-end hit counts are pinned by
    // `decide_hard_reject_does_not_retry` (1 hit) and the transient tests
    // (3 hits); this pins the taxonomy those tests rest on.
    use fluent_llm::decision::DecisionError;
    assert!(DecisionError::Unavailable("down".to_string()).is_retryable());
    assert!(!DecisionError::Rejected("HTTP 400".to_string()).is_retryable());
    assert!(!DecisionError::Decode("garbage".to_string()).is_retryable());
}

#[test]
fn transport_policy_eq_compares_gates_and_hook_identity() {
    use fluent_llm::decision::{DecisionTransport, anonymize_hook};
    let hook = anonymize_hook();
    let a = DecisionTransport::local_only().with_redact(hook.clone());
    let same = DecisionTransport::local_only().with_redact(hook.clone());
    assert!(a.policy_eq(&same), "same hook identity matches");
    assert!(a.policy_eq(&a.clone()), "clone shares hook identity");
    let other_hook = DecisionTransport::local_only().with_redact(anonymize_hook());
    assert!(!a.policy_eq(&other_hook), "distinct hook refuses");
    assert!(
        !a.policy_eq(&DecisionTransport::local_only()),
        "hook vs none refuses"
    );
    assert!(
        !DecisionTransport::local_only()
            .policy_eq(&DecisionTransport::local_only().with_allow_remote(true)),
        "remote gate refuses"
    );
    assert!(
        !DecisionTransport::local_only()
            .policy_eq(&DecisionTransport::local_only().with_audit(std::sync::Arc::new(|_| {}))),
        "audit sink refuses"
    );
}

#[test]
fn local_only_refuses_at_sign_spoof() {
    use fluent_llm::decision::DecisionTransport;
    let transport = DecisionTransport::local_only();
    assert!(
        transport
            .prepare(
                "http://evil.com/x@127.0.0.1",
                "m",
                "hi".to_string()
            )
            .is_err()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn probe_refuses_remote_without_opt_in() {
    let client = LlmClient::new("https://llm.example.invalid", "m");
    let err = client
        .probe_decision_support()
        .await
        .expect_err("remote probe must refuse");
    assert!(matches!(
        err,
        fluent_llm::decision::DecisionError::Rejected(_)
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn probe_refuses_chat_style_when_backend_owns_probing() {
    use std::sync::Arc;
    use fluent_llm::decision::{DecideBackend, Decision, DecisionKind, ScriptedDecideBackend};
    struct OpaqueBackend;
    impl DecideBackend for OpaqueBackend {
        fn decide(
            &self,
            _request: fluent_llm::decision::DecideRequest,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<Decision, fluent_llm::decision::DecisionError>> + Send + '_>,
        > {
            Box::pin(async move {
                Err(fluent_llm::decision::DecisionError::Unavailable(
                    "never".to_string(),
                ))
            })
        }
    }
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(200).json_body(choice_b_body());
    });
    let mut client = LlmClient::new(&server.base_url(), "m");
    client.decider.decide_backend = Some(Arc::new(OpaqueBackend));
    let err = client
        .probe_decision_support()
        .await
        .expect_err("owned probe must refuse chat JSON");
    assert!(matches!(
        err,
        fluent_llm::decision::DecisionError::Rejected(_)
    ));
    mock.assert_hits(0);
    let _ = ScriptedDecideBackend::canned(
        Decision::from_distribution("A", vec![("A".to_string(), 1.0)], "m".to_string(), 1, 0, false)
            .expect("canned"),
    );
    let _ = DecisionKind::Choice;
}
