//! Backend substitution seam tests (tests-first).

use std::sync::Arc;

use fluent_llm::client::LlmClient;
use fluent_llm::decision::{
    DecideBackend, DecideRequest, Decision, DecisionError, Question, QuestionSpec,
    ScriptedDecideBackend,
};

fn spec() -> QuestionSpec {
    QuestionSpec::new()
        .id("q".to_string())
        .version(1)
        .kind("choice".to_string())
        .prompt_template("Pick.".to_string())
        .options_csv("A,B".to_string())
        .act_threshold(0.9)
        .review_threshold(0.7)
        .timeout_ms(5000)
        .cacheable(false)
        .build()
}

fn canned(label: &str) -> Decision {
    Decision::from_distribution(
        label,
        vec![(label.to_string(), 1.0)],
        "stub".to_string(),
        1,
        0,
        false,
    )
    .expect("canned")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn default_none_uses_logprobs_path() {
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(200).json_body(serde_json::json!({
            "id": "c", "object": "chat.completion", "created": 0, "model": "m",
            "choices": [{"index": 0, "finish_reason": "stop",
                "message": {"role": "assistant", "content": "B"},
                "logprobs": {"content": [{"token": "B", "logprob": -0.02,
                    "top_logprobs": [{"token": "B", "logprob": -0.02},
                                     {"token": "A", "logprob": -4.0}]}]}}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        }));
    });
    let client = LlmClient::new(&server.base_url(), "m");
    assert!(client.decider.decide_backend.is_none());
    let s = spec();
    let q = Question {
        spec: &s,
        state: "st",
        question: "q?",
    };
    assert_eq!(client.decide_async(&q).await.expect("logprobs").label, "B");
    mock.assert_hits(1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scripted_backend_substituted_without_http() {
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(500)
            .json_body(serde_json::json!({"error": "must not be hit"}));
    });
    let backend = Arc::new(ScriptedDecideBackend::canned(canned("SCRIPTED")));
    let mut client = LlmClient::new(&server.base_url(), "m");
    client.decider.decide_backend = Some(backend.clone());
    let s = spec();
    let q = Question {
        spec: &s,
        state: "st",
        question: "which?",
    };
    let d = client.decide_async(&q).await.expect("scripted");
    assert_eq!(d.label, "SCRIPTED");
    mock.assert_hits(0);
    assert_eq!(backend.prompts().len(), 1);
    assert!(backend.prompts()[0].contains("which?"));
    // The request carries structured state plus labelled options.
    let seen = backend.requests();
    assert_eq!(seen[0].state, "st");
    assert_eq!(seen[0].options.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batch_default_fans_per_question_in_order() {
    let backend = Arc::new(ScriptedDecideBackend::new(vec![
        Ok(canned("ONE")),
        Ok(canned("TWO")),
        Err(DecisionError::Unavailable("tired".to_string())),
    ]));
    let requests: Vec<DecideRequest> = ["a", "b", "c"]
        .iter()
        .map(|q| DecideRequest {
            instructions: String::new(),
            redacted_policy: None,
            prompt: q.to_string(),
            state: String::new(),
            question: q.to_string(),
            question_id: String::new(),
            options: Vec::new(),
            kind: fluent_llm::decision::DecisionKind::Choice,
            version: 1,
            timeout: std::time::Duration::from_secs(1),
            model: "stub".to_string(),
        })
        .collect();
    let out = backend.decide_batch(requests).await;
    assert_eq!(out.len(), 3);
    assert_eq!(out[0].as_ref().expect("one").label, "ONE");
    assert_eq!(out[1].as_ref().expect("two").label, "TWO");
    assert!(out[2].is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backend_sees_redacted_prompt() {
    use fluent_llm::decision::{DecisionTransport, anonymize_hook};
    let backend = Arc::new(ScriptedDecideBackend::canned(canned("X")));
    let mut client = LlmClient::new("http://127.0.0.1:9", "m");
    client.decider.decide_backend = Some(backend.clone());
    client.decider.decision_transport =
        DecisionTransport::local_only().with_redact(anonymize_hook());
    let s = spec();
    let q = Question {
        spec: &s,
        state: "server 192.168.1.1 down",
        question: "A or B?",
    };
    client.decide_async(&q).await.expect("redacted");
    assert_eq!(backend.prompts().len(), 1);
    assert!(!backend.prompts()[0].contains("192.168.1.1"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backend_sees_redacted_question_and_options() {
    use fluent_llm::decision::{DecisionOption, DecisionTransport, anonymize_hook};
    let backend = Arc::new(ScriptedDecideBackend::canned(canned("X")));
    let mut client = LlmClient::new("http://127.0.0.1:9", "m");
    client.decider.decide_backend = Some(backend.clone());
    client.decider.decision_transport =
        DecisionTransport::local_only().with_redact(anonymize_hook());
    let request = DecideRequest {
        instructions: String::new(),
        redacted_policy: None,
        prompt: "server 192.168.1.1 pick".to_string(),
        state: "from 10.0.0.7".to_string(),
        question: "call jane@example.com?".to_string(),
        question_id: String::new(),
        options: vec![
            DecisionOption {
                label: "A".to_string(),
                description: "route via 192.168.1.1 today".to_string(),
            },
            DecisionOption {
                label: "B".to_string(),
                description: "benign".to_string(),
            },
        ],
        kind: fluent_llm::decision::DecisionKind::Choice,
        version: 1,
        timeout: std::time::Duration::from_secs(1),
        model: "m".to_string(),
    };
    client.decide_request(request).await.expect("redacted");
    let seen = backend.requests();
    assert_eq!(seen.len(), 1);
    let flat = format!(
        "{} {} {} {} {}",
        seen[0].prompt,
        seen[0].state,
        seen[0].question,
        seen[0].options[0].label,
        seen[0].options[0].description
    );
    for secret in ["192.168.1.1", "10.0.0.7", "jane@example.com"] {
        assert!(!flat.contains(secret), "{secret} leaked: {flat}");
    }
    assert!(flat.contains("[IP_ADDRESS]"), "hook applied: {flat}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batch_scrubs_options_before_backend() {
    use fluent_llm::decision::{DecisionOption, DecisionTransport, anonymize_hook};
    let backend = Arc::new(ScriptedDecideBackend::canned(canned("X")));
    let mut client = LlmClient::new("http://127.0.0.1:9", "m");
    client.decider.decide_backend = Some(backend.clone());
    client.decider.decision_transport =
        DecisionTransport::local_only().with_redact(anonymize_hook());
    let requests: Vec<DecideRequest> = (0..2)
        .map(|i| DecideRequest {
            instructions: String::new(),
            redacted_policy: None,
            prompt: "clean".to_string(),
            state: "clean".to_string(),
            question: format!("q{i}?"),
            question_id: String::new(),
            options: vec![DecisionOption {
                label: "A".to_string(),
                description: "via 10.1.2.3 today".to_string(),
            }],
            kind: fluent_llm::decision::DecisionKind::Choice,
            version: 1,
            timeout: std::time::Duration::from_secs(1),
            model: "m".to_string(),
        })
        .collect();
    let outcomes = client.decide_batch_requests(requests, None).await;
    assert!(outcomes.iter().all(Result::is_ok));
    for seen in backend.requests() {
        let flat = format!("{} {}", seen.options[0].label, seen.options[0].description);
        assert!(!flat.contains("10.1.2.3"), "leaked: {flat}");
        assert!(flat.contains("[IP_ADDRESS]"), "hook applied: {flat}");
    }
}

/// A network backend still refuses remote without opt-in before any
/// send: the sender's endpoint policy applies once at its own POST.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_refusal_precedes_backend() {
    use fluent_llm::decision::SystemOneBackend;
    let backend = Arc::new(SystemOneBackend::new(
        "https://llm.example.invalid",
        Default::default(),
    ));
    let mut client = LlmClient::new("https://llm.example.invalid", "m");
    client.decider.decide_backend = Some(backend);
    let s = spec();
    let q = Question {
        spec: &s,
        state: "st",
        question: "q?",
    };
    let err = client.decide_async(&q).await.expect_err("refused");
    assert!(matches!(err, DecisionError::Rejected(_)));
}

/// In-process trusted backends are explicit: a scripted double answers
/// without a fictitious URL grant — no endpoint gate, just redaction.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trusted_backend_needs_no_url_grant() {
    let backend = Arc::new(ScriptedDecideBackend::canned(canned("X")));
    assert!(backend.is_local_trusted());
    let mut client = LlmClient::new("https://llm.example.invalid", "m");
    client.decider.decide_backend = Some(backend.clone());
    let s = spec();
    let q = Question {
        spec: &s,
        state: "st",
        question: "q?",
    };
    let d = client.decide_async(&q).await.expect("trusted answers");
    assert_eq!(d.label, "X");
    assert_eq!(backend.prompts().len(), 1);
}

/// A mid-flight abort over a backend batch preserves per-index alignment:
/// every slot reports `Unavailable`, never a short vector that zips
/// partially into the caller's order.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backend_batch_abort_preserves_slot_count() {
    use std::time::Duration;

    struct Hanging;
    impl DecideBackend for Hanging {
        fn decide(
            &self,
            _request: DecideRequest,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<Decision, DecisionError>> + Send + '_>,
        > {
            Box::pin(async move {
                tokio::time::sleep(Duration::from_secs(30)).await;
                Err(DecisionError::Unavailable("hung".to_string()))
            })
        }
    }

    let mut client = LlmClient::new("http://127.0.0.1:9", "stub");
    client.decider.decide_backend = Some(Arc::new(Hanging));
    let requests: Vec<DecideRequest> = (0..3)
        .map(|i| DecideRequest {
            instructions: String::new(),
            redacted_policy: None,
            prompt: format!("p{i}"),
            state: "st".to_string(),
            question: format!("q{i}?"),
            question_id: String::new(),
            options: Vec::new(),
            kind: fluent_llm::decision::DecisionKind::Choice,
            version: 1,
            timeout: Duration::from_secs(1),
            model: "stub".to_string(),
        })
        .collect();
    let abort = fluent_concurrency::stream::StreamAbort::new();
    let canceller = abort.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        canceller.cancel();
    });
    let out = tokio::time::timeout(
        Duration::from_secs(5),
        client.decide_batch_requests(requests, Some(abort)),
    )
    .await
    .expect("abort must resolve");
    assert_eq!(out.len(), 3, "slot count preserved: {out:?}");
    for slot in &out {
        assert!(
            matches!(slot, Err(DecisionError::Unavailable(_))),
            "every slot canceled, got {slot:?}"
        );
    }
}

/// Over-cap items fail per-index without shifting valid neighbors.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batch_max_options_rejects_only_over_cap_index() {
    use fluent_llm::decision::{DecisionKind, DecisionOption};
    struct Capped;
    impl DecideBackend for Capped {
        fn max_options(&self) -> Option<usize> {
            Some(2)
        }
        fn decide(
            &self,
            request: DecideRequest,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<Decision, DecisionError>> + Send + '_>,
        > {
            let label = format!("ok-{}", request.prompt);
            Box::pin(async move { Ok(canned(&label)) })
        }
    }
    let mut client = LlmClient::new("http://127.0.0.1:9", "m");
    client.decider.decide_backend = Some(Arc::new(Capped));
    fn req(prompt: &str, n: usize) -> DecideRequest {
        DecideRequest {
            instructions: String::new(),
            redacted_policy: None,
            prompt: prompt.to_string(),
            state: "s".to_string(),
            question: "q".to_string(),
            question_id: String::new(),
            options: (0..n)
                .map(|i| DecisionOption {
                    label: format!("O{i}"),
                    description: String::new(),
                })
                .collect(),
            kind: DecisionKind::Choice,
            version: 1,
            timeout: std::time::Duration::from_secs(1),
            model: "m".to_string(),
        }
    }
    let out = client
        .decide_batch_requests(vec![req("a", 1), req("b", 5), req("c", 1)], None)
        .await;
    assert_eq!(out.len(), 3);
    assert!(out[0].is_ok(), "valid head passes: {:?}", out[0]);
    assert!(
        matches!(out[1], Err(DecisionError::Rejected(_))),
        "over-cap middle rejects: {:?}",
        out[1]
    );
    assert!(out[2].is_ok(), "valid tail passes: {:?}", out[2]);
}

/// Backend batch contract violations fail every sent request closed: a
/// short batch must never panic and never shift outcomes between indices.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn short_backend_batch_fails_closed_without_panic() {
    struct Short;
    impl DecideBackend for Short {
        fn decide(
            &self,
            _request: DecideRequest,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<Decision, DecisionError>> + Send + '_>,
        > {
            Box::pin(async { Ok(canned("X")) })
        }
        fn decide_batch(
            &self,
            _requests: Vec<DecideRequest>,
        ) -> fluent_llm::decision::BatchFuture<'_> {
            Box::pin(async { vec![Ok(canned("X"))] })
        }
    }
    let mut client = LlmClient::new("http://127.0.0.1:9", "m");
    client.decider.decide_backend = Some(Arc::new(Short));
    let req = |i: usize| DecideRequest {
        instructions: String::new(),
        redacted_policy: None,
        prompt: format!("p{i}"),
        state: "s".to_string(),
        question: format!("q{i}"),
        question_id: String::new(),
        options: Vec::new(),
        kind: fluent_llm::decision::DecisionKind::Choice,
        version: 1,
        timeout: std::time::Duration::from_secs(1),
        model: "m".to_string(),
    };
    let out = client
        .decide_batch_requests(vec![req(1), req(2)], None)
        .await;
    assert_eq!(out.len(), 2);
    for slot in &out {
        assert!(
            matches!(slot, Err(DecisionError::Decode(_))),
            "short batch fails closed per slot: {slot:?}"
        );
    }
}

/// A padded batch is also a contract violation: extras are not silently
/// ignored because they may signal reordering.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn long_backend_batch_fails_closed_without_panic() {
    struct Long;
    impl DecideBackend for Long {
        fn decide(
            &self,
            _request: DecideRequest,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<Decision, DecisionError>> + Send + '_>,
        > {
            Box::pin(async { Ok(canned("X")) })
        }
        fn decide_batch(
            &self,
            _requests: Vec<DecideRequest>,
        ) -> fluent_llm::decision::BatchFuture<'_> {
            Box::pin(async { vec![Ok(canned("A")), Ok(canned("B")), Ok(canned("C"))] })
        }
    }
    let mut client = LlmClient::new("http://127.0.0.1:9", "m");
    client.decider.decide_backend = Some(Arc::new(Long));
    let req = |i: usize| DecideRequest {
        instructions: String::new(),
        redacted_policy: None,
        prompt: format!("p{i}"),
        state: "s".to_string(),
        question: format!("q{i}"),
        question_id: String::new(),
        options: Vec::new(),
        kind: fluent_llm::decision::DecisionKind::Choice,
        version: 1,
        timeout: std::time::Duration::from_secs(1),
        model: "m".to_string(),
    };
    let out = client
        .decide_batch_requests(vec![req(1), req(2)], None)
        .await;
    assert_eq!(out.len(), 2);
    for slot in &out {
        assert!(
            matches!(slot, Err(DecisionError::Decode(_))),
            "padded batch fails closed per slot: {slot:?}"
        );
    }
}

fn pii_request(label: &str) -> DecideRequest {
    use fluent_llm::decision::DecisionOption;
    DecideRequest {
        instructions: String::new(),
        redacted_policy: None,
        prompt: "pick".to_string(),
        state: "clean".to_string(),
        question: "who?".to_string(),
        question_id: String::new(),
        options: vec![DecisionOption {
            label: label.to_string(),
            description: "owner".to_string(),
        }],
        kind: fluent_llm::decision::DecisionKind::Choice,
        version: 1,
        timeout: std::time::Duration::from_secs(1),
        model: "m".to_string(),
    }
}

/// A label the configured hook would rewrite cannot be sent: labels are
/// ballot identity, and sending them verbatim would bypass the hook.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn identifying_option_label_is_rejected_before_backend() {
    use fluent_llm::decision::{DecisionTransport, anonymize_hook};
    let backend = Arc::new(ScriptedDecideBackend::canned(canned("X")));
    let mut client = LlmClient::new("http://127.0.0.1:9", "m");
    client.decider.decide_backend = Some(backend.clone());
    client.decider.decision_transport =
        DecisionTransport::local_only().with_redact(anonymize_hook());
    let err = client
        .decide_request(pii_request("alice@example.com"))
        .await
        .expect_err("identifying label rejected");
    assert!(matches!(err, DecisionError::Rejected(_)), "got {err:?}");
    let detail = err.to_string();
    assert!(
        !detail.contains("alice@example.com"),
        "rejection must not echo the label: {detail}"
    );
    assert_eq!(backend.requests().len(), 0, "no backend send");
}

/// The chat path must reject the same label before its prompt send,
/// instead of redacting it into a ballot the decoder cannot match.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn identifying_option_label_is_rejected_before_chat_send() {
    use fluent_llm::decision::{DecisionTransport, anonymize_hook};
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(500)
            .json_body(serde_json::json!({"error": "must not be hit"}));
    });
    let mut client = LlmClient::new(&server.base_url(), "m");
    client.decider.decision_transport =
        DecisionTransport::local_only().with_redact(anonymize_hook());
    let err = client
        .decide_request(pii_request("alice@example.com"))
        .await
        .expect_err("identifying label rejected");
    assert!(matches!(err, DecisionError::Rejected(_)), "got {err:?}");
    mock.assert_hits(0);
}

/// Benign labels are still baseline sends: the stability check changes
/// only the identifying-label path.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stable_labels_still_reach_the_backend() {
    use fluent_llm::decision::{DecisionTransport, anonymize_hook};
    let backend = Arc::new(ScriptedDecideBackend::canned(canned("A")));
    let mut client = LlmClient::new("http://127.0.0.1:9", "m");
    client.decider.decide_backend = Some(backend.clone());
    client.decider.decision_transport =
        DecisionTransport::local_only().with_redact(anonymize_hook());
    client
        .decide_request(pii_request("A"))
        .await
        .expect("stable label sends");
    assert_eq!(backend.requests().len(), 1);
}
