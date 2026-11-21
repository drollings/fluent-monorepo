use std::sync::Arc;

use crate::protocol::{ChatMessage, LlmConfig, LlmError, LlmRequestQueue};

/// Chat-transport internals (single send-and-parse path) and
/// output-shaping heuristics, split out so this file keeps the public
/// surface only. Paths are unchanged: every name below re-exports
/// through `client::`.
pub mod heuristics;
pub(crate) mod transport;

pub use heuristics::{
    extract_comment_tag, is_blank_or_plausible, is_malformed_response, model_name, strip_preamble,
    strip_think_block,
};
pub(crate) use transport::{
    chat_complete_http_inner_async, merge_extra_params, post_chat_json_async,
};

/// Trait for chat backends — sends messages and returns a response string.
///
/// Implemented by `LlmClient` (production) and test stubs.
pub trait ChatBackend: Send + Sync {
    fn chat_complete(&self, messages: &[ChatMessage]) -> Result<String, LlmError>;

    /// Chat completion with per-call extra body parameters merged on top of
    /// the backend's configured defaults (e.g. `response_format` for
    /// constrained decoding). The default implementation ignores `extras` and
    /// delegates to [`chat_complete`](Self::chat_complete), so stubs, mock
    /// backends, and transports without a per-call extras seam keep working
    /// unchanged — only backends that honor per-call extras need to override.
    fn chat_complete_with_extras(
        &self,
        messages: &[ChatMessage],
        extras: &serde_json::Value,
    ) -> Result<String, LlmError> {
        let _ = extras;
        self.chat_complete(messages)
    }
}

pub struct LlmClient {
    pub api_base: String,
    pub model: String,
    pub config: LlmConfig,
    pub queue: Option<Arc<LlmRequestQueue>>,
    pub decision_transport: crate::decision::DecisionTransport,
    pub decide_backend: Option<Arc<dyn crate::decision::DecideBackend>>,
}

impl Clone for LlmClient {
    fn clone(&self) -> Self {
        Self {
            api_base: self.api_base.clone(),
            model: self.model.clone(),
            config: self.config.clone(),
            queue: self.queue.clone(),
            decision_transport: self.decision_transport.clone(),
            decide_backend: self.decide_backend.clone(),
        }
    }
}

impl LlmClient {
    pub fn new(api_base: &str, model: &str) -> Self {
        let config = LlmConfig::new()
            .api_url(api_base.to_string())
            .model(model.to_string())
            .build();
        Self {
            api_base: api_base.trim_end_matches('/').to_string(),
            model: model.to_string(),
            config,
            queue: None,
            decision_transport: crate::decision::DecisionTransport::local_only(),
            decide_backend: None,
        }
    }

    pub fn with_queue(api_base: &str, model: &str, queue: Arc<LlmRequestQueue>) -> Self {
        let config = LlmConfig::new()
            .api_url(api_base.to_string())
            .model(model.to_string())
            .build();
        Self {
            api_base: api_base.trim_end_matches('/').to_string(),
            model: model.to_string(),
            config,
            queue: Some(queue),
            decision_transport: crate::decision::DecisionTransport::local_only(),
            decide_backend: None,
        }
    }

    /// Attaches a pre-built `LlmRequestQueue` (worker pool) and a fully
    /// resolved `LlmConfig` (think flag, debug, show_prompts, timeout).
    /// Prefer this over [`with_queue`](Self::with_queue) when the config
    /// carries non-default fields, since `with_queue` rebuilds a default
    /// `LlmConfig` and silently drops `think`, `debug`, etc.
    pub fn with_queue_and_config(queue: Arc<LlmRequestQueue>, config: LlmConfig) -> Self {
        let api_base = config.api_url.trim_end_matches('/').to_string();
        let model = config.model.clone();
        Self {
            api_base,
            model,
            config,
            queue: Some(queue),
            decision_transport: crate::decision::DecisionTransport::local_only(),
            decide_backend: None,
        }
    }

    pub fn with_config(config: LlmConfig) -> Self {
        let api_base = config.api_url.trim_end_matches('/').to_string();
        let model = config.model.clone();
        Self {
            api_base,
            model,
            config,
            queue: None,
            decision_transport: crate::decision::DecisionTransport::local_only(),
            decide_backend: None,
        }
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn config(&self) -> &LlmConfig {
        &self.config
    }

    /// Native async chat completion. Uses the caller's tokio runtime and a
    /// shared `reqwest::Client`. If a custom `LlmRequestQueue` is configured,
    /// the request is submitted through that queue's worker pool; otherwise
    /// the HTTP call is made directly.
    ///
    /// When a queue is attached, the call awaits the queue's worker future
    /// — this is fully async, so it composes correctly with `tokio::spawn`,
    /// `Scope::spawn`, and `Limiter::run` without requiring `Handle::block_on`.
    pub async fn chat_complete_async(&self, messages: &[ChatMessage]) -> Result<String, LlmError> {
        self.chat_complete_with_extra_async(messages, None).await
    }

    /// Async chat completion with per-call extra body parameters merged on top
    /// of the client's configured `extra_body_params`. This is the seam that
    /// lets callers request constrained decoding (`response_format` /
    /// `json_schema`) for a single call without changing the shared config.
    pub async fn chat_complete_with_extras_async(
        &self,
        messages: &[ChatMessage],
        extras: &serde_json::Value,
    ) -> Result<String, LlmError> {
        self.chat_complete_with_extra_async(messages, Some(extras))
            .await
    }

    /// Core async chat completion. `extras` (per-call body params) are merged
    /// on top of the client's configured `extra_body_params`; `None` sends the
    /// configured defaults unchanged.
    async fn chat_complete_with_extra_async(
        &self,
        messages: &[ChatMessage],
        extras: Option<&serde_json::Value>,
    ) -> Result<String, LlmError> {
        let merged = merge_extra_params(self.config.extra_body_params.as_ref(), extras);
        match &self.queue {
            Some(q) => {
                let mut config = self.config.clone();
                config.extra_body_params = merged;
                let task = crate::protocol::LlmTask {
                    messages: messages.to_vec(),
                    config,
                };
                q.submit(task).await
            }
            None => {
                chat_complete_http_async(
                    &self.api_base,
                    messages,
                    &self.model,
                    self.config.think,
                    self.config.timeout,
                    merged.as_ref(),
                    self.config.debug,
                    self.config.show_prompts,
                )
                .await
            }
        }
    }

    /// Sync adapter for `chat_complete_async`. Uses `tokio::task::block_in_place`
    /// when inside a tokio runtime to prevent worker-thread starvation; falls
    /// back to the process-wide fallback runtime when no runtime is active.
    pub fn chat_complete(&self, messages: &[ChatMessage]) -> Result<String, LlmError> {
        let client = self.clone();
        let messages = messages.to_vec();
        block_on(client.chat_complete_async(&messages))
    }

    /// Sync adapter for `chat_complete_with_extras_async` — the per-call
    /// extras seam for synchronous callers (e.g. the classifier stage).
    pub fn chat_complete_with_extras(
        &self,
        messages: &[ChatMessage],
        extras: &serde_json::Value,
    ) -> Result<String, LlmError> {
        let client = self.clone();
        let messages = messages.to_vec();
        let extras = extras.clone();
        block_on(client.chat_complete_with_extras_async(&messages, &extras))
    }
}

impl ChatBackend for LlmClient {
    fn chat_complete(&self, messages: &[ChatMessage]) -> Result<String, LlmError> {
        self.chat_complete(messages)
    }

    fn chat_complete_with_extras(
        &self,
        messages: &[ChatMessage],
        extras: &serde_json::Value,
    ) -> Result<String, LlmError> {
        self.chat_complete_with_extras(messages, extras)
    }
}

/// Single-token decision extras: one greedy token with its distribution.
fn decision_extras() -> serde_json::Value {
    serde_json::json!({
        "max_tokens": 1,
        "temperature": 0,
        "logprobs": true,
        "top_logprobs": 10,
    })
}

impl LlmClient {
    /// Native-async bounded judgment over a rendered `Question`.
    ///
    /// Routes through the configured `DecideBackend` when one is set,
    /// else the logprobs-over-chat adapter. Bypasses an attached
    /// `LlmRequestQueue`: queue handlers return content only and drop the
    /// `logprobs` the decoder needs. Pure render/decode/policy steps stay
    /// in `decision::wvr`; no I/O ever lives in `WorkUnit::execute`.
    ///
    /// ```rust,no_run
    /// use fluent_llm::client::{block_on, LlmClient};
    /// use fluent_llm::decision::{Question, QuestionSpec};
    ///
    /// # let client = LlmClient::new("http://127.0.0.1:8080", "model");
    /// # let spec = QuestionSpec::new()
    /// #     .id("q".to_string()).version(1).kind("choice".to_string())
    /// #     .prompt_template("Pick.".to_string()).options_csv("A,B".to_string())
    /// #     .act_threshold(0.9).review_threshold(0.7)
    /// #     .timeout_ms(2000).cacheable(false).build();
    /// let question = Question { spec: &spec, state: "st", question: "qq?" };
    /// let decision = block_on(client.decide_async(&question));
    /// ```
    pub async fn decide_async(
        &self,
        question: &crate::decision::Question<'_>,
    ) -> Result<crate::decision::Decision, crate::decision::DecisionError> {
        use crate::decision::{DecideRequest, DecisionError, DecisionOption};
        let spec = question.spec;
        spec.validate()
            .map_err(|e| DecisionError::Rejected(e.to_string()))?;
        self.decide_request(DecideRequest {
            prompt: question.render(),
            state: question.state.to_string(),
            question: question.question.to_string(),
            options: spec
                .options()
                .into_iter()
                .map(|label| DecisionOption {
                    label,
                    description: String::new(),
                })
                .collect(),
            kind: spec
                .kind_enum()
                .map_err(|e| DecisionError::Rejected(e.to_string()))?,
            version: spec.version,
            timeout: std::time::Duration::from_millis(spec.timeout_ms),
            model: self.model.clone(),
        })
        .await
    }

    /// Owned-parts decide seam: prompt in, decision out. Routes through
    /// `decide_request` with empty state/question (logprobs path unchanged).
    ///
    /// ```rust,no_run
    /// use fluent_llm::client::{block_on, LlmClient};
    /// use fluent_llm::decision::DecisionKind;
    ///
    /// # let client = LlmClient::new("http://127.0.0.1:8080", "model");
    /// let decision = block_on(client.decide_prompt(
    ///     "sky blue? A or B?".to_string(),
    ///     vec!["A".to_string(), "B".to_string()],
    ///     DecisionKind::Choice,
    ///     1,
    ///     std::time::Duration::from_secs(2),
    /// ));
    /// ```
    pub async fn decide_prompt(
        &self,
        prompt: String,
        candidates: Vec<String>,
        kind: crate::decision::DecisionKind,
        version: u64,
        timeout: std::time::Duration,
    ) -> Result<crate::decision::Decision, crate::decision::DecisionError> {
        use crate::decision::{DecideRequest, DecisionOption};
        self.decide_request(DecideRequest {
            prompt,
            state: String::new(),
            question: String::new(),
            options: candidates
                .into_iter()
                .map(|label| DecisionOption {
                    label,
                    description: String::new(),
                })
                .collect(),
            kind,
            version,
            timeout,
            model: self.model.clone(),
        })
        .await
    }

    /// One judgment over an owned request: redaction boundary first, then
    /// the configured backend or the logprobs adapter. The single path
    /// behind `decide_async`, `decide_prompt`, and bulk fan-out.
    ///
    /// ```rust,no_run
    /// use fluent_llm::client::{block_on, LlmClient};
    /// use fluent_llm::decision::{DecideRequest, DecisionKind};
    ///
    /// # let client = LlmClient::new("http://127.0.0.1:8080", "model");
    /// let decision = block_on(client.decide_request(DecideRequest {
    ///     prompt: "hi".to_string(),
    ///     state: "st".to_string(),
    ///     question: "hi".to_string(),
    ///     options: Vec::new(),
    ///     kind: DecisionKind::Choice,
    ///     version: 1,
    ///     timeout: std::time::Duration::from_secs(2),
    ///     model: "model".to_string(),
    /// }));
    /// ```
    pub async fn decide_request(
        &self,
        request: crate::decision::DecideRequest,
    ) -> Result<crate::decision::Decision, crate::decision::DecisionError> {
        use crate::decision::{DecisionError, DecisionKind};
        let mut request = request;
        let prepared = self.decision_transport.prepare(
            &self.api_base,
            &self.model,
            std::mem::take(&mut request.prompt),
        )?;
        if let Some(backend) = &self.decide_backend {
            request.prompt = prepared.text;
            request.state = self.decision_transport.redact_text(&request.state);
            return backend.decide(request).await;
        }
        let messages = vec![ChatMessage {
            role: "user".into(),
            content: prepared.text,
        }];
        let messages_json =
            serde_json::to_value(&messages).map_err(|e| DecisionError::Rejected(e.to_string()))?;
        let merged = merge_extra_params(
            self.config.extra_body_params.as_ref(),
            Some(&decision_extras()),
        );
        let body = crate::openai::build_openai_chat_body(
            &self.model,
            &messages_json,
            merged.as_ref(),
            false,
            self.config.think,
        );
        let url = crate::url::chat_completions_url(&self.api_base);
        let timeout = request.timeout;
        let version = request.version;
        let kind = request.kind;
        let candidates: Vec<String> = request.options.into_iter().map(|o| o.label).collect();
        let start = std::time::Instant::now();
        let value = common_core::retry::retry_async(3, 100, 50, LlmError::is_retryable, || {
            let url = &url;
            let body = &body;
            let model = &self.model;
            async move { post_chat_json_async(url, body, timeout, model).await }
        })
        .await
        .map_err(DecisionError::from)?;
        let latency_ms = start.elapsed().as_millis() as u64;
        let option_refs: Vec<&str> = candidates.iter().map(String::as_str).collect();
        let mut decision = match kind {
            DecisionKind::Choice => {
                crate::decision::decode_choice(&value, &option_refs, &self.model, version)?
            }
            DecisionKind::Score => {
                crate::decision::decode_score(&value, &option_refs, &self.model, version)?
            }
            DecisionKind::Noul => crate::decision::decode_noul(&value, &self.model, version)?,
        };
        decision.latency_ms = latency_ms;
        Ok(decision)
    }

    /// Batch judgments: the configured backend's multi-question path, else
    /// sequential single calls. Outputs align with inputs. A fired abort
    /// short-circuits to per-item `Unavailable` without calling.
    ///
    /// ```rust,no_run
    /// use fluent_llm::client::{block_on, LlmClient};
    ///
    /// # let client = LlmClient::new("http://127.0.0.1:8080", "model");
    /// let outcomes = block_on(client.decide_batch_requests(Vec::new(), None));
    /// assert_eq!(outcomes, Vec::new());
    /// ```
    pub async fn decide_batch_requests(
        &self,
        requests: Vec<crate::decision::DecideRequest>,
        abort: Option<fluent_concurrency::stream::StreamAbort>,
    ) -> Vec<Result<crate::decision::Decision, crate::decision::DecisionError>> {
        use crate::decision::DecisionError;
        if abort
            .as_ref()
            .is_some_and(fluent_concurrency::stream::StreamAbort::is_cancelled)
        {
            return requests
                .iter()
                .map(|_| {
                    Err(DecisionError::Unavailable(
                        "bulk submit canceled".to_string(),
                    ))
                })
                .collect();
        }
        let Some(backend) = &self.decide_backend else {
            let mut outcomes = Vec::with_capacity(requests.len());
            for request in requests {
                outcomes.push(self.decide_request(request).await);
            }
            return outcomes;
        };
        match abort {
            None => backend.decide_batch(requests).await,
            Some(signal) => {
                tokio::select! {
                    outcomes = backend.decide_batch(requests) => outcomes,
                    () = signal.cancelled() => {
                        vec![Err(DecisionError::Unavailable("bulk submit canceled".to_string()))]
                    }
                }
            }
        }
    }

    /// Capability probe: one 1-token call reporting whether this endpoint
    /// returns logprobs and honors the no-think setting. Single attempt, no
    /// retry — a probe diagnoses, it does not burn backoff budget. Transport
    /// failure surfaces as `Unavailable`; the caller decides what follows.
    ///
    /// ```rust,no_run
    /// use fluent_llm::client::{block_on, LlmClient};
    ///
    /// # let client = LlmClient::new("http://127.0.0.1:8080", "model");
    /// let probe = block_on(client.probe_decision_support());
    /// ```
    pub async fn probe_decision_support(
        &self,
    ) -> Result<crate::decision::DecisionProbe, crate::decision::DecisionError> {
        use crate::decision::DecisionError;
        let messages = vec![ChatMessage {
            role: "user".into(),
            content: "Reply with only the letter A.".to_string(),
        }];
        let messages_json =
            serde_json::to_value(&messages).map_err(|e| DecisionError::Rejected(e.to_string()))?;
        let merged = merge_extra_params(
            self.config.extra_body_params.as_ref(),
            Some(&decision_extras()),
        );
        let body = crate::openai::build_openai_chat_body(
            &self.model,
            &messages_json,
            merged.as_ref(),
            false,
            self.config.think,
        );
        let url = crate::url::chat_completions_url(&self.api_base);
        let value = post_chat_json_async(&url, &body, self.config.timeout, &self.model)
            .await
            .map_err(DecisionError::from)?;
        Ok(crate::decision::DecisionProbe::read(&value))
    }
}

/// Run a future to completion synchronously, reusing the canonical runtime
/// bridging: inside a multi-threaded tokio runtime it drives the future via
/// `tokio::task::block_in_place` (avoiding worker-thread starvation); inside a
/// current-thread runtime (where `block_in_place` panics) and with no active
/// runtime it falls back to plain `block_on` / the process-wide fallback
/// runtime.
///
/// The implementation delegates to `common_core::runtime::block_on` — the
/// workspace's single canonical sync→async bridge.
pub fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    common_core::runtime::block_on(fut)
}

/// Async chat completion HTTP call. Honors `LlmConfig::timeout` via
/// `tokio::time::timeout` on the whole request/response.
///
/// `extra_body_params` are merged into the HTTP request body to supply
/// model-level inference parameters (e.g. `num_ctx`, `temperature`).
pub async fn chat_complete_http_async(
    api_base: &str,
    messages: &[ChatMessage],
    model: &str,
    think: Option<bool>,
    timeout: std::time::Duration,
    extra_body_params: Option<&serde_json::Value>,
    debug: bool,
    show_prompts: bool,
) -> Result<String, LlmError> {
    let url = crate::url::chat_completions_url(api_base);
    let result = chat_complete_http_inner_async(
        &url,
        messages,
        model,
        think,
        timeout,
        extra_body_params,
        debug,
        show_prompts,
    )
    .await?;
    if result.is_empty() {
        Err(LlmError::NoResponse)
    } else {
        Ok(result)
    }
}

/// Sync adapter for `chat_complete_http_async`. Forwards to the caller's
/// tokio runtime when one is active, otherwise the fallback runtime.
pub fn chat_complete_http(
    api_base: &str,
    messages: &[ChatMessage],
    model: &str,
    think: Option<bool>,
    extra_body_params: Option<&serde_json::Value>,
    debug: bool,
    show_prompts: bool,
) -> Result<String, LlmError> {
    // Zero timeout disables the timeout to preserve the original behavior
    // of the sync `chat_complete_http` (which had no timeout).
    let fut = chat_complete_http_async(
        api_base,
        messages,
        model,
        think,
        std::time::Duration::ZERO,
        extra_body_params,
        debug,
        show_prompts,
    );
    block_on(fut)
}

#[cfg(test)]
#[path = "../tests/client.rs"]
mod tests;
