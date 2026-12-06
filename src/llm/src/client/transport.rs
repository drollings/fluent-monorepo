//! Chat-transport internals: the single send-and-parse path plus the
//! queued body-building inner call and the config-layer extras merge.
//!
//! `client.rs` keeps the public surface (`LlmClient`, `ChatBackend`,
//! `block_on`, `chat_complete_http*`); everything that touches the
//! wire lives here.
use crate::http_class::HttpClass;
use crate::protocol::{ChatMessage, LlmError};
use common_core::http::shared_http_client_no_timeout;

/// Merge per-call `extras` on top of the client's configured `base`
/// `extra_body_params` (extras win on key conflicts). Returns `None` only when
/// both are absent; non-object values degrade to an empty object so the merge
/// never drops configured params.
///
/// Composed on top of the single wire-format merge (`openai::apply_params`,
/// M12) — this is the config-layer variant: it merges two `Option` layers
/// into one instead of applying onto a request body.
pub(crate) fn merge_extra_params(
    base: Option<&serde_json::Value>,
    extras: Option<&serde_json::Value>,
) -> Option<serde_json::Value> {
    let mut merged = serde_json::Value::Object(serde_json::Map::new());
    crate::openai::apply_params(&mut merged, base, &[]);
    crate::openai::apply_params(&mut merged, extras, &[]);
    if merged.as_object().is_some_and(serde_json::Map::is_empty) {
        None
    } else {
        Some(merged)
    }
}

/// Inner async request — returns `Ok(content)` or `Ok("")` on empty.
/// Never returns reasoning_content as the answer.
///
/// `extra_body_params` are merged into the JSON body after the built-in
/// fields but before stream/think overrides, so they can supply model-level
/// defaults (e.g. `num_ctx`, `temperature`, `max_tokens`) that are then
/// superseded by call-specific overrides.
pub(crate) async fn chat_complete_http_inner_async(
    url: &str,
    messages: &[ChatMessage],
    model: &str,
    think: Option<bool>,
    timeout: std::time::Duration,
    extra_body_params: Option<&serde_json::Value>,
    debug: bool,
    show_prompts: bool,
) -> Result<String, LlmError> {
    let messages_json = serde_json::to_value(messages).map_err(|e| LlmError::Api(e.to_string()))?;
    let body = crate::openai::build_openai_chat_body(
        model,
        &messages_json,
        extra_body_params,
        false,
        think,
    );

    if show_prompts {
        eprintln!("=== LLM PROMPT ===");
        eprintln!("URL: {url}");
        eprintln!("Model: {model}");
        for msg in messages {
            eprintln!("--- {} ---", msg.role);
            eprintln!("{}", msg.content);
        }
        eprintln!("=== END PROMPT ===");
    } else if debug {
        eprintln!("[llm] model={model} url={url} messages={}", messages.len());
    }

    let parsed = post_chat_json_async(url, &body, timeout, model).await?;

    // Extract content from choices[0].message.content.
    // reasoning_content is NEVER the answer — it is the model's internal
    // think block and must never leak to callers.
    let content = parsed
        .get("choices")
        .and_then(|c| c.as_array())
        .and_then(|choices| choices.first())
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
        .unwrap_or("");

    if show_prompts {
        eprintln!("=== LLM RESPONSE ===");
        eprintln!("{content}");
        eprintln!("=== END RESPONSE ===");
    }

    Ok(content.to_string())
}

/// The single send-and-parse path: POST `body` to the chat-completions `url`,
/// map status via `HttpClass`, bound by `timeout` (zero disables), and return
/// the full parsed response `Value`.
///
/// Both the content-only path above and the decision seam compose this — one
/// HTTP path, one status mapping, one timeout rule. Callers extract what they
/// need from the returned `Value` without resending.
pub(crate) async fn post_chat_json_async(
    url: &str,
    body: &serde_json::Value,
    timeout: std::time::Duration,
    model: &str,
) -> Result<serde_json::Value, LlmError> {
    if let Err(e) = crate::url::validate_https_or_local_http(url) {
        return Err(LlmError::Api(e.to_string()));
    }
    let client = shared_http_client_no_timeout();
    let body_str = serde_json::to_string(body).map_err(|e| LlmError::Api(e.to_string()))?;

    let send_fut = async {
        let builder = client
            .post(url)
            .header("Content-Type", "application/json")
            .body(body_str);
        let builder = if timeout.is_zero() {
            builder
        } else {
            builder.timeout(timeout)
        };
        let response = builder
            .send()
            .await
            .map_err(|e| LlmError::Http(e.to_string()))?;
        if !response.status().is_success() {
            let status = response.status();
            let class = HttpClass::from_status(status.as_u16());
            if class.is_retryable() {
                return Err(LlmError::RateLimited);
            }
            // Include the server's message body (truncated): a bare
            // `HTTP 400` is undiagnosable — the fork explains itself
            // (`ambiguous: multiple instances…`, `model or instance not
            // found…`) and that text belongs in the error, not just the
            // server log. Best-effort: an unreadable body degrades to the
            // status-only form. Bounded via the shared char truncation so
            // error paths never log unbounded bodies.
            let snippet = response
                .text()
                .await
                .map(|t| common_core::string::truncate_chars(t.trim(), 500))
                .unwrap_or_default();
            return Err(LlmError::Api(if snippet.is_empty() {
                format!("HTTP {status}")
            } else {
                format!("HTTP {status}: {snippet}")
            }));
        }
        response
            .text()
            .await
            .map_err(|e| LlmError::Api(e.to_string()))
    };

    let start = std::time::Instant::now();
    tracing::debug!(
        target: "llm.client",
        model = %model,
        url = %url,
        timeout_ms = timeout.as_millis() as u64,
        "chat completion request"
    );

    let body_str = if timeout.is_zero() {
        send_fut.await?
    } else {
        match tokio::time::timeout(timeout, send_fut).await {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => return Err(e),
            Err(_) => {
                tracing::warn!(
                    target: "llm.client",
                    model = %model,
                    url = %url,
                    timeout_ms = timeout.as_millis() as u64,
                    latency_ms = start.elapsed().as_millis() as u64,
                    "chat completion timed out"
                );
                return Err(LlmError::Http(format!(
                    "request timed out after {}ms",
                    timeout.as_millis()
                )));
            }
        }
    };

    tracing::debug!(
        target: "llm.client",
        model = %model,
        url = %url,
        latency_ms = start.elapsed().as_millis() as u64,
        body_len = body_str.len(),
        "chat completion response"
    );

    let parsed: serde_json::Value =
        serde_json::from_str(&body_str).map_err(|e| LlmError::Api(e.to_string()))?;
    Ok(parsed)
}
