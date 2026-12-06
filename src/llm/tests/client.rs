use super::*;
use crate::client::transport::merge_extra_params;

#[test]
fn test_client_creation() {
    let client = LlmClient::new("http://localhost:11434/v1", "llama3");
    assert_eq!(client.model(), "llama3");
}

#[test]
fn test_chat_message_serde() {
    let msg = ChatMessage {
        role: "user".into(),
        content: "hello".into(),
    };
    let json = serde_json::to_string(&msg).unwrap();
    let msg2: ChatMessage = serde_json::from_str(&json).unwrap();
    assert_eq!(msg.content, msg2.content);
}

#[test]
fn test_llm_config_builder() {
    let config = LlmConfig::new()
        .api_url("http://localhost:11434/v1".into())
        .model("llama3".into())
        .think(true)
        .timeout(std::time::Duration::from_secs(5))
        .debug(true)
        .show_prompts(false)
        .build();
    assert_eq!(config.model, "llama3");
    assert_eq!(config.think, Some(true));
    assert_eq!(config.timeout, std::time::Duration::from_secs(5));
}

#[test]
fn test_client_with_config() {
    let config = LlmConfig::new()
        .api_url("http://localhost:11434/v1".into())
        .model("llama3".into())
        .build();
    let client = LlmClient::with_config(config);
    assert_eq!(client.model(), "llama3");
}

#[test]
fn test_merge_extra_params_matrix() {
    // Single table-driven home for the merge matrix (was seven one-case
    // tests): identical cases, one body. Rows carry a name for failure
    // messages plus base/extras/want.
    struct MergeCase {
        name: &'static str,
        base: Option<serde_json::Value>,
        extras: Option<serde_json::Value>,
        want: Option<serde_json::Value>,
    }
    impl MergeCase {
        fn of(
            name: &'static str,
            base: Option<serde_json::Value>,
            extras: Option<serde_json::Value>,
            want: Option<serde_json::Value>,
        ) -> Self {
            Self {
                name,
                base,
                extras,
                want,
            }
        }
    }
    let response_format = serde_json::json!({"response_format": {"type": "json_object"}});
    let cases = vec![
        MergeCase::of("none/both", None, None, None),
        MergeCase::of(
            "base-only",
            Some(serde_json::json!({"temperature": 0.5})),
            None,
            Some(serde_json::json!({"temperature": 0.5})),
        ),
        MergeCase::of(
            "extras-only",
            None,
            Some(response_format.clone()),
            Some(response_format.clone()),
        ),
        MergeCase::of(
            "extras-win-on-conflict",
            Some(serde_json::json!({"temperature": 0.5, "num_ctx": 8192})),
            Some(serde_json::json!({"temperature": 0.1})),
            Some(serde_json::json!({"temperature": 0.1, "num_ctx": 8192})),
        ),
        MergeCase::of(
            "disjoint-keys",
            Some(serde_json::json!({"temperature": 0.5})),
            Some(response_format.clone()),
            Some(serde_json::json!({
                "temperature": 0.5,
                "response_format": {"type": "json_object"}
            })),
        ),
        // A non-object base must not panic or leak; extras still win.
        MergeCase::of(
            "non-object-base-degrades-to-empty",
            Some(serde_json::json!(42)),
            Some(response_format.clone()),
            Some(response_format.clone()),
        ),
        MergeCase::of(
            "non-object-extras-ignored",
            Some(serde_json::json!({"temperature": 0.5})),
            Some(serde_json::json!("not-an-object")),
            Some(serde_json::json!({"temperature": 0.5})),
        ),
    ];
    for case in &cases {
        assert_eq!(
            merge_extra_params(case.base.as_ref(), case.extras.as_ref()),
            case.want,
            "merge case: {}",
            case.name
        );
    }
}

#[test]
fn test_chat_complete_with_extras_invokes_seam() {
    // The seam must be the same callable surface as chat_complete for a
    // queue-less client: it compiles and routes through the shared async
    // path (unreachable endpoint here, so we assert the error shape only).
    let client = LlmClient::new("http://127.0.0.1:1/v1", "llama3");
    let messages = vec![ChatMessage {
        role: "user".into(),
        content: "hi".into(),
    }];
    let extras = serde_json::json!({"response_format": {"type": "json_object"}});
    let result = client.chat_complete_with_extras(&messages, &extras);
    assert!(
        result.is_err(),
        "unreachable endpoint must surface an error"
    );
}

#[test]
fn test_model_name_strips_prefix() {
    assert_eq!(model_name("ollama:embeddinggemma"), "embeddinggemma");
    assert_eq!(model_name("model"), "model");
    assert_eq!(model_name("a:b:c"), "b:c");
    assert_eq!(model_name(""), "");
}

#[test]
fn test_strip_think_block_html() {
    let result = strip_think_block("<think>hidden</think>visible");
    assert_eq!(result, "visible");
}

#[test]
fn test_strip_think_block_bracket() {
    let result = strip_think_block("[THINK]hidden[/THINK]visible");
    assert_eq!(result, "visible");
}

#[test]
fn test_strip_think_block_no_tags() {
    let result = strip_think_block("no tags here");
    assert_eq!(result, "no tags here");
}

#[test]
fn test_strip_preamble_let_me() {
    let result = strip_preamble("let me explain\nfoo bar");
    assert_eq!(result, "foo bar");
}

#[test]
fn test_strip_preamble_here_is() {
    let result = strip_preamble("here is the answer\n42");
    assert_eq!(result, "42");
}

#[test]
fn test_strip_preamble_no_match() {
    let result = strip_preamble("hello world");
    assert_eq!(result, "hello world");
}

#[test]
fn test_is_malformed_response_empty() {
    assert!(is_malformed_response(""));
    assert!(is_malformed_response("   "));
}

#[test]
fn test_is_malformed_response_dangling_end() {
    assert!(is_malformed_response("something with"));
    assert!(is_malformed_response("answer is to"));
}

#[test]
fn test_is_malformed_response_ends_with_question() {
    assert!(is_malformed_response("what is this?"));
}

#[test]
fn test_is_malformed_response_generic_self_ref() {
    assert!(is_malformed_response("this function"));
}

#[test]
fn test_is_malformed_response_overly_generic() {
    assert!(is_malformed_response("function"));
    assert!(is_malformed_response("helper"));
}

#[test]
fn test_is_malformed_response_llm_preamble() {
    assert!(is_malformed_response(
        "here's a function that does something"
    ));
}

#[test]
fn test_is_malformed_response_valid() {
    assert!(!is_malformed_response(
        "Computes the SHA-256 hash of the input string."
    ));
}

#[test]
fn test_is_malformed_response_valid_long() {
    assert!(!is_malformed_response(
        "Parses command-line arguments and prints the result."
    ));
}

#[test]
fn test_extract_comment_tag() {
    let result = extract_comment_tag("prefix<comment>hello world</comment>suffix");
    assert_eq!(result, Some("hello world"));
}

#[test]
fn test_extract_comment_tag_no_match() {
    let result = extract_comment_tag("no tags here");
    assert_eq!(result, None);
}

#[test]
fn test_is_blank_or_plausible() {
    assert!(is_blank_or_plausible(""));
    assert!(is_blank_or_plausible("Computes the hash."));
    assert!(!is_blank_or_plausible("ab"));
    assert!(!is_blank_or_plausible("function"));
}

fn chat_body() -> serde_json::Value {
    serde_json::json!({
        "id": "cmpl-1", "object": "chat.completion", "created": 0, "model": "m",
        "choices": [{"index": 0, "finish_reason": "stop",
                     "message": {"role": "assistant", "content": "hello world"}}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 2, "total_tokens": 3}
    })
}

fn one_message() -> Vec<ChatMessage> {
    vec![ChatMessage {
        role: "user".into(),
        content: "hi".into(),
    }]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_chat_complete_http_happy_path() {
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(200).json_body(chat_body());
    });
    let client = LlmClient::new(&server.base_url(), "m");
    let result = client.chat_complete(&one_message()).expect("chat complete");
    assert_eq!(result, "hello world");
    mock.assert_hits(1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_chat_complete_http_rate_limited_is_retryable() {
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(503)
            .json_body(serde_json::json!({"error": {"message": "overloaded"}}));
    });
    let client = LlmClient::new(&server.base_url(), "m");
    let err = client
        .chat_complete(&one_message())
        .expect_err("rate limited");
    assert_eq!(err, LlmError::RateLimited);
    assert!(err.is_retryable());
    mock.assert_hits(1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_chat_complete_http_client_error_is_api() {
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(404).body("not found");
    });
    let client = LlmClient::new(&server.base_url(), "m");
    let err = client.chat_complete(&one_message()).expect_err("404");
    assert!(matches!(err, LlmError::Api(_)));
    assert!(!err.is_retryable());
    mock.assert_hits(1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_chat_complete_http_client_error_carries_body() {
    // The fork explains its 400s (`ambiguous: multiple instances…`,
    // `model or instance not found…`): that text must reach the caller,
    // or a bare `HTTP 400` is undiagnosable downstream.
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(400).body(
            r#"{"error":{"code":400,"message":"ambiguous: multiple instances and no default for 'm'","type":"invalid_request_error"}}"#,
        );
    });
    let client = LlmClient::new(&server.base_url(), "m");
    let err = client.chat_complete(&one_message()).expect_err("400");
    assert!(matches!(err, LlmError::Api(_)));
    assert!(!err.is_retryable());
    let msg = err.to_string();
    assert!(
        msg.starts_with("API error: HTTP 400"),
        "status-first shape preserved for typed parsers, got: {msg}"
    );
    assert!(
        msg.contains("ambiguous: multiple instances"),
        "server explanation surfaces, got: {msg}"
    );
    mock.assert_hits(1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_chat_complete_empty_content_is_no_response() {
    let server = httpmock::MockServer::start();
    server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(200).json_body(serde_json::json!({
            "id": "cmpl-1", "object": "chat.completion", "created": 0, "model": "m",
            "choices": [{"index": 0, "finish_reason": "stop",
                         "message": {"role": "assistant", "content": ""}}],
            "usage": {"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0}
        }));
    });
    let client = LlmClient::new(&server.base_url(), "m");
    let err = client
        .chat_complete(&one_message())
        .expect_err("empty content");
    assert_eq!(err, LlmError::NoResponse);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_chat_complete_malformed_json_is_api_error() {
    let server = httpmock::MockServer::start();
    server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(200).body("this is not json");
    });
    let client = LlmClient::new(&server.base_url(), "m");
    let err = client.chat_complete(&one_message()).expect_err("malformed");
    assert!(matches!(err, LlmError::Api(_)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_chat_complete_unreachable_endpoint_is_http_error() {
    // A refused loopback port is a transport failure -> Http (retryable).
    let client = LlmClient::new("http://127.0.0.1:1", "m");
    let err = client.chat_complete(&one_message()).expect_err("refused");
    assert!(matches!(err, LlmError::Http(_)));
    assert!(err.is_retryable());
}

#[tokio::test]
async fn test_client_ctors_agree_on_base_and_model() {
    // The single-construction seam: every constructor trims the trailing
    // slash and carries model/config identically; no call site builds the
    // struct literally.
    let queue = std::sync::Arc::new(crate::protocol::LlmRequestQueue::new(
        fluent_concurrency::tokio_runtime(),
        &crate::protocol::LlmQueueConfig {
            worker_count: 1,
            queue_capacity: 4,
        },
        crate::llm_queue::default_handler(),
    ));
    let config = LlmConfig::new()
        .api_url("http://localhost:11434/v1/".into())
        .model("llama3".into())
        .think(true)
        .build();
    let a = LlmClient::new("http://localhost:11434/v1/", "llama3");
    let c = LlmClient::with_config(config.clone());
    let d = LlmClient::with_queue_and_config(std::sync::Arc::clone(&queue), config.clone());
    for client in [&a, &c, &d] {
        assert_eq!(client.chat.api_base(), "http://localhost:11434/v1");
        assert_eq!(client.model(), "llama3");
    }
    assert!(a.chat.queue.is_none());
    assert!(d.chat.queue.is_some());
    // `with_queue_and_config` preserves non-default fields.
    assert_eq!(d.chat.config().think, Some(true));
    assert_eq!(c.chat.config().think, Some(true));
}

struct SlowStub {
    delay: std::time::Duration,
    current: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    peak: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl crate::client::ChatBackend for SlowStub {
    fn chat_complete(&self, _messages: &[ChatMessage]) -> Result<String, LlmError> {
        let cur = self
            .current
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        self.peak
            .fetch_max(cur, std::sync::atomic::Ordering::SeqCst);
        std::thread::sleep(self.delay);
        self.current
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        Ok("slow-ok".to_string())
    }
}

/// A timed-out permit-aware call keeps capacity until the thread exits.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn permit_aware_slow_stub_holds_capacity_across_timeout() {
    use std::sync::Arc;
    let current = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let peak = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let stub = Arc::new(SlowStub {
        delay: std::time::Duration::from_millis(150),
        current: Arc::clone(&current),
        peak: Arc::clone(&peak),
    });
    let limiter = fluent_concurrency::pool::Limiter::new(1);
    let permit = limiter.acquire_owned().await;
    let msgs = one_message();
    let _ = tokio::time::timeout(
        std::time::Duration::from_millis(20),
        stub.chat_complete_async_with_permit(msgs, permit),
    )
    .await;
    // Capacity is still held by the detached thread: a second acquire waits.
    let waited = tokio::time::timeout(
        std::time::Duration::from_millis(20),
        limiter.acquire_owned(),
    )
    .await;
    assert!(
        waited.is_err(),
        "permit stays held until the blocking thread exits"
    );
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(peak.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// Native transport completes without occupying a blocking thread.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_transport_executes_natively() {
    let server = httpmock::MockServer::start();
    server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(200).json_body(chat_body());
    });
    let transport = crate::chat_transport::ChatTransport::new(&server.base_url(), "m");
    let out = transport
        .chat_complete_async(&one_message())
        .await
        .expect("native async completes");
    assert_eq!(out, "hello world");
    let arc = std::sync::Arc::new(transport);
    let out = arc
        .chat_complete_async_arc(one_message())
        .await
        .expect("arc entry delegates natively");
    assert_eq!(out, "hello world");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn per_request_timeout_is_honored() {
    use crate::client::transport::post_chat_json_async;
    let server = httpmock::MockServer::start();
    server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(200)
            .delay(std::time::Duration::from_millis(300))
            .json_body(chat_body());
    });
    let url = crate::url::chat_completions_url(&server.base_url());
    let body = serde_json::json!({"model": "m"});
    // A generous per-request budget succeeds.
    let ok = post_chat_json_async(&url, &body, std::time::Duration::from_secs(60), "m").await;
    assert!(ok.is_ok(), "60s budget must succeed, got {ok:?}");
    // A tight budget fails promptly instead of waiting for the body.
    let err = post_chat_json_async(&url, &body, std::time::Duration::from_millis(50), "m")
        .await
        .expect_err("50ms budget must time out");
    assert!(matches!(err, crate::protocol::LlmError::Http(_)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn zero_timeout_disables_guard() {
    use crate::client::transport::post_chat_json_async;
    let server = httpmock::MockServer::start();
    server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(200).json_body(chat_body());
    });
    let url = crate::url::chat_completions_url(&server.base_url());
    let body = serde_json::json!({"model": "m"});
    let ok = post_chat_json_async(&url, &body, std::time::Duration::ZERO, "m").await;
    assert!(ok.is_ok());
}
