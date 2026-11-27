use super::*;
#[allow(unused_imports)]
use fluent_types::openai_wire::{RouterMessage, RouterMessageContent};
fn make_test_request(content: &str) -> RouterRequest {
    RouterRequest {
        model: "test-model".into(),
        messages: vec![RouterMessage {
            role: "user".into(),
            content: RouterMessageContent::Text(content.into()),
            tool_calls: None,
            tool_call_id: None,
        }],
        temperature: None,
        max_tokens: None,
        stream: None,
        tools: None,
        tool_choice: None,
        session_id: None,
        agent_id: None,
        adapter: None,
        instance: None,
        snapshot: None,
        id_slot: None,
        metadata: Default::default(),
    }
}

// A stub backend for testing decorators
struct StubBackend {
    responses: std::sync::Mutex<Vec<Result<RouterResponse, DispatchError>>>,
}

impl StubBackend {
    // Returns a trait object, not Self - the retry decorator needs the
    // erased backend. Scoped-allow: clippy's new_ret_no_self false positive.
    #[allow(clippy::new_ret_no_self)]
    fn new(responses: Vec<Result<RouterResponse, DispatchError>>) -> Arc<dyn DispatchBackend> {
        Arc::new(StubBackend {
            responses: std::sync::Mutex::new(responses),
        })
    }
}

impl DispatchBackend for StubBackend {
    fn complete(
        &self,
        _request: RouterRequest,
        _model: String,
        _params: Option<Value>,
        idle_timeout: std::time::Duration,
        total_timeout: std::time::Duration,
        _filter_thinking: bool,
    ) -> Pin<Box<dyn Future<Output = Result<RouterResponse, DispatchError>> + Send>> {
        let _ = (idle_timeout, total_timeout);
        let mut guard = self.responses.lock().unwrap();
        let result = guard.remove(0);
        Box::pin(async move { result })
    }

    fn stream_complete_with_abort(
        &self,
        _request: RouterRequest,
        _model: String,
        _params: Option<Value>,
        _idle_timeout: std::time::Duration,
        _total_timeout: std::time::Duration,
        _filter_thinking: bool,
        _abort: Option<StreamAbort>,
    ) -> Pin<Box<dyn Future<Output = Result<StreamHandle, DispatchError>> + Send>> {
        let mut guard = self.responses.lock().unwrap();
        let result = guard.remove(0);
        Box::pin(async move {
            match result {
                Ok(_) => {
                    let abort = StreamAbort::new();
                    let (_, rx) = http_body_util::channel::Channel::new(32);
                    Ok(StreamHandle {
                        model: "test".into(),
                        body: StreamBody {
                            inner: rx,
                            abort: abort.clone(),
                        },
                        answer: None,
                        abort,
                    })
                }
                Err(e) => Err(e),
            }
        })
    }
}

fn dummy_response() -> RouterResponse {
    RouterResponse {
        id: "test-id".into(),
        object: "chat.completion".into(),
        created: 0,
        model: "test-model".into(),
        choices: vec![],
        usage: fluent_types::openai_wire::Usage::default(),
    }
}

// -----------------------------------------------------------------------
// Routing-fields body builder (instance/snapshot/id_slot)
// -----------------------------------------------------------------------

#[test]
fn routing_fields_reach_outgoing_body_only_when_set() {
    let request = make_test_request("hi");

    // None set -> no routing fields in the body.
    let params = params_with_routing_fields(None, None, None, None);
    let body = build_chat_body(&request, "m", params.as_ref(), false, false).unwrap();
    let obj = body.as_object().unwrap();
    assert!(obj.get("instance").is_none());
    assert!(obj.get("snapshot").is_none());
    assert!(obj.get("id_slot").is_none());

    // All set -> present in the outgoing body.
    let params = params_with_routing_fields(None, Some("ledger"), Some("readfiles"), Some(3));
    let body = build_chat_body(&request, "m", params.as_ref(), false, false).unwrap();
    let obj = body.as_object().unwrap();
    assert_eq!(obj["instance"], "ledger");
    assert_eq!(obj["snapshot"], "readfiles");
    assert_eq!(obj["id_slot"], 3);
}

#[test]
fn routing_fields_merge_into_existing_params() {
    let params = serde_json::json!({"temperature": 0.2});
    let merged = params_with_routing_fields(Some(params), Some("scratch"), None, Some(0));
    let obj = merged.expect("merged params");
    assert_eq!(obj["temperature"], 0.2);
    assert_eq!(obj["instance"], "scratch");
    assert_eq!(obj["id_slot"], 0);
    assert!(obj.get("snapshot").is_none());
}

#[test]
fn snapshot_fields_ignored_for_one_shot_contexts() {
    // `snapshot`/`id_slot` targeting a one-shot context are dropped with a
    // debug log (inapplicable fields, never errors); the instance itself
    // still reaches the body.
    let (instance, snapshot, id_slot) =
        filter_routing_fields_for_session(Some("scratch"), Some("snap"), Some(2), false);
    assert_eq!(instance, Some("scratch"));
    assert!(snapshot.is_none(), "one-shot drops snapshot");
    assert!(id_slot.is_none(), "one-shot drops id_slot");

    let (instance, snapshot, id_slot) =
        filter_routing_fields_for_session(Some("agent"), Some("snap"), Some(2), true);
    assert_eq!(instance, Some("agent"));
    assert_eq!(snapshot, Some("snap"), "session keeps snapshot");
    assert_eq!(id_slot, Some(2), "session keeps id_slot");

    // No instance targeted: fields pass through untouched (group dispatch
    // resolves the concrete context server-side).
    let (_, snapshot, id_slot) =
        filter_routing_fields_for_session(None, Some("snap"), Some(2), false);
    assert_eq!(snapshot, Some("snap"));
    assert_eq!(id_slot, Some(2));
}

// -----------------------------------------------------------------------
// RetryBackend tests
// -----------------------------------------------------------------------

#[tokio::test]
async fn retry_success_on_first_attempt() {
    let inner = StubBackend::new(vec![Ok(dummy_response())]);
    let backend = RetryBackend::new(inner, 2, 1);
    let result = backend
        .complete(
            make_test_request("hi"),
            "m".into(),
            None,
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(30),
            false,
        )
        .await;
    assert!(result.is_ok());
}

#[tokio::test]
#[ignore = "heavy (~1s): real-timer 1s retry backoff; run via `make test-heavy`"]
async fn retry_on_transient_then_succeed() {
    let inner = StubBackend::new(vec![Err(DispatchError::RateLimited), Ok(dummy_response())]);
    let backend = RetryBackend::new(inner, 2, 1);
    let result = backend
        .complete(
            make_test_request("hi"),
            "m".into(),
            None,
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(30),
            false,
        )
        .await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn retry_short_circuit_on_non_retryable() {
    let inner = StubBackend::new(vec![Err(DispatchError::ResponseParse("bad json".into()))]);
    let backend = RetryBackend::new(inner, 2, 1);
    let result = backend
        .complete(
            make_test_request("hi"),
            "m".into(),
            None,
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(30),
            false,
        )
        .await;
    assert!(result.is_err());
    assert!(matches!(
        result.unwrap_err(),
        DispatchError::ResponseParse(_)
    ));
}

#[tokio::test]
#[ignore = "heavy (~1s): real-timer 1s retry backoff; run via `make test-heavy`"]
async fn retry_exhaustion_returns_last_error() {
    let inner = StubBackend::new(vec![
        Err(DispatchError::RateLimited),
        Err(DispatchError::RateLimited),
    ]);
    let backend = RetryBackend::new(inner, 1, 1);
    let result = backend
        .complete(
            make_test_request("hi"),
            "m".into(),
            None,
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(30),
            false,
        )
        .await;
    assert!(result.is_err());
}

// -----------------------------------------------------------------------
// BackendChain tests
// -----------------------------------------------------------------------

#[tokio::test]
async fn fallback_first_backend_succeeds() {
    let b1 = StubBackend::new(vec![Ok(dummy_response())]);
    let b2 = StubBackend::new(vec![Ok(dummy_response())]);
    let backend = BackendChain::new(vec![b1, b2]);
    let result = backend
        .complete(
            make_test_request("hi"),
            "m".into(),
            None,
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(30),
            false,
        )
        .await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn fallback_falls_through_on_transient_error() {
    let b1 = StubBackend::new(vec![Err(DispatchError::RateLimited)]);
    let b2 = StubBackend::new(vec![Ok(dummy_response())]);
    let backend = BackendChain::new(vec![b1, b2]);
    let result = backend
        .complete(
            make_test_request("hi"),
            "m".into(),
            None,
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(30),
            false,
        )
        .await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn fallback_short_circuits_on_4xx() {
    let b1 = StubBackend::new(vec![Err(DispatchError::Http("HTTP 400".into()))]);
    let b2 = StubBackend::new(vec![Ok(dummy_response())]);
    let backend = BackendChain::new(vec![b1, b2]);
    let result = backend
        .complete(
            make_test_request("hi"),
            "m".into(),
            None,
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(30),
            false,
        )
        .await;
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("400"));
}

#[tokio::test]
async fn fallback_all_backends_fail() {
    let b1 = StubBackend::new(vec![Err(DispatchError::Http("HTTP 503".into()))]);
    let b2 = StubBackend::new(vec![Err(DispatchError::Http("HTTP 502".into()))]);
    let backend = BackendChain::new(vec![b1, b2]);
    let result = backend
        .complete(
            make_test_request("hi"),
            "m".into(),
            None,
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(30),
            false,
        )
        .await;
    assert!(result.is_err());
    assert!(matches!(result.unwrap_err(), DispatchError::Http(_)));
}

#[tokio::test]
#[ignore = "heavy (~1s): real-timer 1s retry backoff; run via `make test-heavy`"]
async fn retry_stream_transient_then_succeed() {
    let inner = StubBackend::new(vec![Err(DispatchError::RateLimited), Ok(dummy_response())]);
    let backend = RetryBackend::new(inner, 2, 1);
    let result = backend
        .stream_complete(
            make_test_request("hi"),
            "m".into(),
            None,
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(30),
            false,
        )
        .await;
    assert!(result.is_ok());
}

// -----------------------------------------------------------------------
// Timeout enforcement tests
// -----------------------------------------------------------------------

/// An upstream that accepts TCP connections but never responds. A buffered
/// dispatch against it must resolve with a timeout error, not hang forever.
#[tokio::test]
async fn complete_times_out_against_never_responding_upstream() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let _server = tokio::spawn(async move {
        // Hold every accepted connection open without responding so the
        // peer's `send()` stalls until the total timeout fires.
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });

    let backend = OpenAiChatBackend::new(reqwest::Client::new(), format!("http://{addr}"));
    let total_timeout = std::time::Duration::from_millis(200);
    let start = std::time::Instant::now();

    let result = tokio::time::timeout(
        total_timeout + std::time::Duration::from_secs(2),
        backend.complete(
            make_test_request("hi"),
            "m".into(),
            None,
            total_timeout,
            total_timeout,
            false,
        ),
    )
    .await;

    let elapsed = start.elapsed();
    assert!(
        result.is_ok(),
        "complete() must not hang on a stalled upstream"
    );
    let err = result.unwrap().unwrap_err();
    assert!(
        matches!(&err, DispatchError::Http(msg) if msg.contains("timeout")),
        "expected a timeout DispatchError, got: {err}"
    );
    assert!(
        elapsed < total_timeout + std::time::Duration::from_secs(2),
        "complete() returned after {elapsed:?}, expected ~{}ms",
        total_timeout.as_millis()
    );
}

#[test]
fn parse_group_miss_fork_json_shape() {
    // The fork's real 503 payload is JSON with `error.message`.
    let body = r#"{"error":{"code":503,"message":"no free instance in group 'swarm'","type":"unavailable_error"}}"#;
    assert_eq!(parse_group_miss(body).as_deref(), Some("swarm"));
}

#[test]
fn parse_group_miss_raw_marker_fallback() {
    // A non-JSON body carrying the marker still resolves via the substring
    // fallback (no regression).
    let body = "upstream 503: no free instance in group 'fast'";
    assert_eq!(parse_group_miss(body).as_deref(), Some("fast"));
}

#[test]
fn parse_group_miss_generic_503_returns_none() {
    // A generic 503 without the group-miss marker -> None.
    assert_eq!(parse_group_miss(r#"{"error":{"message":"oom"}}"#), None);
    assert_eq!(parse_group_miss("Internal Server Error"), None);
}

#[tokio::test]
async fn complete_sends_bearer_token_from_api_key_env() {
    // An external endpoint's `api_key` names an env var; the backend sends
    // its value as `Authorization: Bearer`. A missing variable degrades to
    // no header (fail-open).
    use std::sync::Mutex;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let seen_for_task = seen.clone();

    let body = r#"{"id":"x","object":"chat.completion","model":"m","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}"#;
    let body_owned = body.to_string();
    let _server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(&mut stream);
        let mut request_line = String::new();
        let _ = reader.read_line(&mut request_line).await;
        let mut auth = None;
        let mut content_length = 0usize;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).await.is_err() {
                return;
            }
            if line == "\r\n" {
                break;
            }
            if let Some(v) = line.to_lowercase().strip_prefix("authorization:") {
                auth = Some(v.trim().to_string());
            }
            if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                content_length = v.trim().parse().unwrap_or(0);
            }
        }
        *seen_for_task.lock().unwrap() = auth;
        let mut buf = vec![0u8; content_length];
        if content_length > 0 && reader.read_exact(&mut buf).await.is_err() {
            return;
        }
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_owned}",
            body_owned.len()
        );
        let _ = stream.write_all(resp.as_bytes()).await;
        let _ = stream.flush().await;
    });

    // Preserve the previous env value so the test restores it.
    let old = std::env::var("TEST_LLAMA_CPP_API_KEY").ok();
    unsafe { std::env::set_var("TEST_LLAMA_CPP_API_KEY", "s3cret-token") };

    let backend = OpenAiChatBackend::new(reqwest::Client::new(), format!("http://{addr}"))
        .with_api_key(Some("TEST_LLAMA_CPP_API_KEY".to_string()));
    let result = backend
        .complete(
            make_test_request("hi"),
            "m".into(),
            None,
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(30),
            false,
        )
        .await;
    assert!(result.is_ok(), "dispatch succeeds: {result:?}");

    // Restore env.
    match old {
        Some(v) => unsafe { std::env::set_var("TEST_LLAMA_CPP_API_KEY", v) },
        None => unsafe { std::env::remove_var("TEST_LLAMA_CPP_API_KEY") },
    }

    let auth = seen.lock().unwrap().clone();
    assert_eq!(
        auth.as_deref().map(str::to_lowercase).as_deref(),
        Some("bearer s3cret-token"),
        "external api_key env var sent as Authorization: Bearer"
    );
}

#[tokio::test]
async fn complete_omits_auth_when_api_key_env_missing() {
    // An unreadable api_key env var must not fail the request — dispatch
    // proceeds without an auth header (fail-open), matching the frontier
    // backend convention.
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let body = r#"{"id":"x","object":"chat.completion","model":"m","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}"#;
    let body_owned = body.to_string();
    let _server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(&mut stream);
        let mut request_line = String::new();
        let _ = reader.read_line(&mut request_line).await;
        let mut content_length = 0usize;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).await.is_err() {
                return;
            }
            if line == "\r\n" {
                break;
            }
            if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                content_length = v.trim().parse().unwrap_or(0);
            }
        }
        let mut buf = vec![0u8; content_length];
        if content_length > 0 && reader.read_exact(&mut buf).await.is_err() {
            return;
        }
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_owned}",
            body_owned.len()
        );
        let _ = stream.write_all(resp.as_bytes()).await;
        let _ = stream.flush().await;
    });

    // No env var set: the backend must still complete the request.
    let old = std::env::var("TEST_LLAMA_CPP_MISSING_KEY").ok();
    unsafe { std::env::remove_var("TEST_LLAMA_CPP_MISSING_KEY") };

    let backend = OpenAiChatBackend::new(reqwest::Client::new(), format!("http://{addr}"))
        .with_api_key(Some("TEST_LLAMA_CPP_MISSING_KEY".to_string()));
    let result = backend
        .complete(
            make_test_request("hi"),
            "m".into(),
            None,
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(30),
            false,
        )
        .await;
    assert!(
        result.is_ok(),
        "dispatch succeeds without an auth header: {result:?}"
    );

    if let Some(v) = old {
        unsafe { std::env::set_var("TEST_LLAMA_CPP_MISSING_KEY", v) };
    }
}

#[tokio::test]
async fn stream_group_miss_yields_instance_group_miss() {
    // The streaming 503 branch shares `parse_group_miss`: a fork-shaped
    // JSON group-miss on the stream connection yields `InstanceGroupMiss`.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let body = r#"{"error":{"code":503,"message":"no free instance in group 'swarm'","type":"unavailable_error"}}"#;
    let body_len = body.len();
    let body_owned = body.to_string();
    let _server = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                continue;
            };
            let body_owned = body_owned.clone();
            tokio::spawn(async move {
                use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
                let mut reader = BufReader::new(&mut stream);
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).await.is_err() {
                    return;
                }
                let mut content_length = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.is_err() {
                        return;
                    }
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                        content_length = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut buf = vec![0u8; content_length];
                if content_length > 0 && reader.read_exact(&mut buf).await.is_err() {
                    return;
                }
                let resp = format!(
                    "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: {body_len}\r\nConnection: close\r\n\r\n{body_owned}"
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.flush().await;
            });
        }
    });

    let backend = OpenAiChatBackend::new(reqwest::Client::new(), format!("http://{addr}"));
    let result = backend
        .stream_complete(
            make_test_request("hi"),
            "m".into(),
            None,
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(30),
            false,
        )
        .await;
    let Err(err) = result else {
        panic!("streaming group-miss must error")
    };
    assert!(
        matches!(&err, DispatchError::InstanceGroupMiss { group } if group == "swarm"),
        "expected InstanceGroupMiss(swarm), got: {err}"
    );
}

// -----------------------------------------------------------------------
// Abort propagation tests
// -----------------------------------------------------------------------

/// A stub upstream that streams one SSE chunk and then holds the connection
/// open, recording whether the router closed it (the abort must drop the
/// upstream connection instead of draining the generation to the end).
#[tokio::test]
async fn stream_abort_drops_upstream_and_finalizes_partial_answer() {
    use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let peer_closed = Arc::new(AtomicBool::new(false));
    let peer_closed_task = peer_closed.clone();

    let _server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        {
            let mut reader = BufReader::new(&mut stream);
            let mut request_line = String::new();
            if reader.read_line(&mut request_line).await.is_err() {
                return;
            }
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).await.is_err() {
                    return;
                }
                if line == "\r\n" {
                    break;
                }
                if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                    content_length = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; content_length];
            if content_length > 0 && reader.read_exact(&mut body).await.is_err() {
                return;
            }
        } // drop the reader so the response can be written

        // One SSE chunk, then keep the connection open (no last-chunk), so
        // the router's forwarding task parks on the next `chunk()`.
        let chunk1 = r#"data: {"id":"x","object":"chat.completion.chunk","model":"m","choices":[{"index":0,"delta":{"content":"hello"},"finish_reason":null}]}"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n",
            chunk1.len(),
            chunk1,
        );
        let _ = stream.write_all(resp.as_bytes()).await;
        let _ = stream.flush().await;

        // Detect the router closing the connection on abort.
        let mut sink = [0u8; 64];
        loop {
            match stream.read(&mut sink).await {
                Ok(0) => {
                    peer_closed_task.store(true, AtomicOrdering::SeqCst);
                    break;
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
    });

    let backend = OpenAiChatBackend::new(reqwest::Client::new(), format!("http://{addr}"));
    let abort = StreamAbort::new();
    let handle = backend
        .stream_complete_with_abort(
            make_test_request("hi"),
            "m".into(),
            None,
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(30),
            false,
            Some(abort),
        )
        .await
        .expect("stream connects");
    assert!(!handle.abort.is_cancelled());

    // Simulate the client abort: hyper drops the response body. The body
    // drop-guard fires the signal, and the forwarding task closes the
    // upstream connection.
    drop(handle.body);
    assert!(
        handle.abort.is_cancelled(),
        "body drop fires the abort signal"
    );

    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !peer_closed.load(AtomicOrdering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("router closed the upstream connection on abort");

    // The partial answer is finalized so the ledger records what was
    // streamed before the abort rather than a stub label. Whether the
    // first chunk was consumed before the abort is a scheduling race, so
    // accept either the full partial content or (if the abort won the
    // race) an empty-but-finalized answer — the load-bearing assertion is
    // that `finalize` ran on the abort path at all.
    let answer = handle.answer.as_ref().expect("answer present");
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while answer.get().is_none() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("partial answer finalized on abort");
    let content = answer.get().expect("finalized on abort");
    assert!(
        content.is_empty() || content == "hello",
        "partial answer must be a prefix of the streamed content, got: {content:?}"
    );
}

#[test]
fn pin_filtering_forces_wire_switch_off() {
    let params = serde_json::json!({"chat_template_kwargs": {"enable_thinking": true}});
    let mut body = serde_json::json!({
        "model": "m",
        "chat_template_kwargs": {"enable_thinking": true},
    });
    pin_thinking_kwargs(&mut body, Some(&params), true);
    assert_eq!(
        body["chat_template_kwargs"]["enable_thinking"],
        serde_json::Value::Bool(false),
        "filtering pins the wire switch off despite params asking for thinking"
    );
}

#[test]
fn pin_live_translates_flat_enable_onto_wire_switch() {
    let params = serde_json::json!({"enable_thinking": true});
    let mut body = serde_json::json!({
        "model": "m",
        "chat_template_kwargs": {"enable_thinking": false},
    });
    pin_thinking_kwargs(&mut body, Some(&params), false);
    assert_eq!(
        body["chat_template_kwargs"]["enable_thinking"],
        serde_json::Value::Bool(true),
        "flat enable_thinking:true must reach the nested switch servers read"
    );
}

#[test]
fn pin_live_leaves_explicit_switch_and_defaults_alone() {
    // Explicit true stays true without a flat bool.
    let mut body = serde_json::json!({
        "model": "m",
        "chat_template_kwargs": {"enable_thinking": true},
    });
    pin_thinking_kwargs(&mut body, None, false);
    assert_eq!(
        body["chat_template_kwargs"]["enable_thinking"],
        serde_json::Value::Bool(true)
    );
    // Absent thinking keys keep the canonical default (off).
    let mut body = serde_json::json!({
        "model": "m",
        "chat_template_kwargs": {"enable_thinking": false},
    });
    pin_thinking_kwargs(&mut body, None, false);
    assert_eq!(
        body["chat_template_kwargs"]["enable_thinking"],
        serde_json::Value::Bool(false)
    );
}

#[test]
fn routing_fields_filter_borrows_without_allocating() {
    // Allocation budget: the filter only drops or passes fields through, so
    // it returns borrows into its inputs — pointer-identical, never cloned.
    let instance = String::from("agent");
    let snapshot = String::from("snap");
    let (i, s, id) =
        filter_routing_fields_for_session(Some(&instance), Some(&snapshot), Some(2), true);
    assert!(std::ptr::eq(i.unwrap(), instance.as_str()));
    assert!(std::ptr::eq(s.unwrap(), snapshot.as_str()));
    assert_eq!(id, Some(2));
    // One-shot drops snapshot/id_slot but still borrows the instance.
    let (i, s, id) =
        filter_routing_fields_for_session(Some(&instance), Some(&snapshot), Some(2), false);
    assert!(std::ptr::eq(i.unwrap(), instance.as_str()));
    assert!(s.is_none());
    assert!(id.is_none());
}

/// The stream fan-out task runs on the injected runtime (not the ambient
/// spawner): one spawn through `with_runtime`, and the assembled answer is
/// unaffected by the routing.
#[tokio::test]
async fn stream_fanout_uses_injected_runtime() {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let _server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        {
            let mut reader = BufReader::new(&mut stream);
            let mut request_line = String::new();
            if reader.read_line(&mut request_line).await.is_err() {
                return;
            }
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).await.is_err() {
                    return;
                }
                if line == "\r\n" {
                    break;
                }
                if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                    content_length = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; content_length];
            if content_length > 0 && reader.read_exact(&mut body).await.is_err() {
                return;
            }
        }
        let chunk = r#"data: {"id":"x","object":"chat.completion.chunk","model":"m","choices":[{"index":0,"delta":{"content":"hello"},"finish_reason":"stop"}]}"#;
        // Same single-chunk framing as the abort-path stub: chunk line, then
        // close. The `stop` finish reason drives the deterministic
        // finalize-and-return path (no abort involved).
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n",
            chunk.len(),
            chunk,
        );
        let _ = stream.write_all(resp.as_bytes()).await;
        let _ = stream.flush().await;
    });

    let counting = Arc::new(crate::test_support::CountingRuntime::new(
        fluent_concurrency::tokio_runtime(),
    ));
    let backend = OpenAiChatBackend::new(reqwest::Client::new(), format!("http://{addr}"))
        .with_runtime(counting.clone());
    let handle = backend
        .stream_complete_with_abort(
            make_test_request("hi"),
            "m".into(),
            None,
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(30),
            false,
            None,
        )
        .await
        .expect("stream connects");
    let answer = handle.answer.as_ref().expect("answer present");
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while answer.get().is_none() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("forwarding task finalizes the answer");
    // Finalize ran (the task executed to a terminal path — content delivery
    // through the hand-rolled stub is timing-dependent, so only presence is
    // pinned, exactly like the abort-path test's prefix assertion).
    assert!(answer.get().is_some(), "forwarding task ran to finalize");
    assert_eq!(
        counting.spawn_count(),
        1,
        "exactly the fan-out task routes through the injected runtime"
    );
}

// -----------------------------------------------------------------------
// Context-overflow taxonomy (log forensics: the `quick` 8192-token window
// died on an 8483-token prompt, retried the identical bytes, then
// dead-ended in a 200 carrying an ERROR body)
// -----------------------------------------------------------------------

#[test]
fn parse_context_overflow_fork_shape() {
    // Our fork's refusal, bare.
    let body =
        "request (8483 tokens) exceeds the available context size (8192 tokens), try increasing it";
    assert_eq!(parse_context_overflow(body), Some((Some(8483), Some(8192))));
}

#[test]
fn parse_context_overflow_json_wrapped() {
    // Same refusal JSON-wrapped (`{"error":{"message":...}}`).
    let body = r#"{"error":{"code":400,"message":"request (8483 tokens) exceeds the available context size (8192 tokens)","type":"invalid_request_error"}}"#;
    assert_eq!(parse_context_overflow(body), Some((Some(8483), Some(8192))));
}

#[test]
fn parse_context_overflow_openai_shape() {
    // OpenAI-style refusals carry the marker without counts.
    let body = r#"{"error":{"code":"context_length_exceeded","message":"This model's maximum context length is 8192 tokens"}}"#;
    assert_eq!(parse_context_overflow(body), Some((None, None)));
    let bare = "maximum context length exceeded";
    assert_eq!(parse_context_overflow(bare), Some((None, None)));
}

#[test]
fn parse_context_overflow_generic_400_returns_none() {
    // A generic 400 without the overflow marker is not an overflow.
    assert_eq!(
        parse_context_overflow(r#"{"error":{"message":"bad request"}}"#),
        None
    );
    assert_eq!(
        parse_context_overflow("no free instance in group 'x'"),
        None
    );
}

#[test]
fn context_overflow_error_semantics() {
    // Deterministic at the target level (never retried), but the chain
    // continues past it — the only variant with split retry/chain meaning.
    let overflow = DispatchError::ContextOverflow {
        needed_tokens: Some(8483),
        available_tokens: Some(8192),
        detail: "x".into(),
    };
    assert!(
        !overflow.is_retryable(),
        "same-target retry is always doomed"
    );
    assert!(
        overflow.continues_chain(),
        "fallbacks and ladders still run"
    );
    assert!(
        !DispatchError::Http("HTTP 400 Bad Request".into()).continues_chain(),
        "generic HTTP errors keep the old chain-stop meaning"
    );
}

#[tokio::test]
async fn retry_backend_does_not_retry_context_overflow() {
    // One doomed attempt, never two: the retry decorator keys off
    // `is_retryable`, which is false for overflows. A retry would consume
    // the `Ok` second response — the surviving `Err` proves it did not.
    let overflow = || DispatchError::ContextOverflow {
        needed_tokens: Some(8483),
        available_tokens: Some(8192),
        detail: "request too large".into(),
    };
    let retrying = RetryBackend::new(
        StubBackend::new(vec![Err(overflow()), Ok(dummy_response())]),
        3,
        0,
    );
    let result = retrying
        .complete(
            make_test_request("hi"),
            "m".into(),
            None,
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(30),
            false,
        )
        .await;
    assert!(
        matches!(result, Err(DispatchError::ContextOverflow { .. })),
        "overflow surfaces without a same-target retry: {result:?}"
    );
}

#[tokio::test]
async fn complete_maps_400_overflow_body_to_context_overflow() {
    // End to end over loopback: the fork's 400 refusal body becomes the
    // typed overflow (with counts), not a generic HTTP error.
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let body =
        "request (8483 tokens) exceeds the available context size (8192 tokens), try increasing it";
    let body_owned = body.to_string();
    let _server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(&mut stream);
        let mut request_line = String::new();
        let _ = reader.read_line(&mut request_line).await;
        let mut content_length = 0usize;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).await.is_err() {
                return;
            }
            if line == "\r\n" {
                break;
            }
            if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                content_length = v.trim().parse().unwrap_or(0);
            }
        }
        let mut buf = vec![0u8; content_length];
        if content_length > 0 && reader.read_exact(&mut buf).await.is_err() {
            return;
        }
        let resp = format!(
            "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_owned}",
            body_owned.len()
        );
        let _ = stream.write_all(resp.as_bytes()).await;
        let _ = stream.flush().await;
    });

    let backend = OpenAiChatBackend::new(reqwest::Client::new(), format!("http://{addr}"));
    let result = backend
        .complete(
            make_test_request("hi"),
            "m".into(),
            None,
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(30),
            false,
        )
        .await;
    match result {
        Err(DispatchError::ContextOverflow {
            needed_tokens,
            available_tokens,
            ..
        }) => {
            assert_eq!(needed_tokens, Some(8483));
            assert_eq!(available_tokens, Some(8192));
        }
        other => panic!("expected ContextOverflow, got: {other:?}"),
    }
}
