use std::future::Future;
use std::sync::Arc;

use crate::protocol::{ChatMessage, LlmConfig, LlmError, LlmRequestQueue};

/// Chat-transport internals (single send-and-parse path) and
/// output-shaping heuristics, split out so this file keeps the public
/// surface only. Paths are unchanged: every name below re-exports
/// through `client::`.
pub mod heuristics;
pub(crate) mod transport;

/// Split-out halves of the former `LlmClient` god-object. Wired at the
/// crate root (`crate::{chat_transport, decider}`); re-exported here so
/// `client::{chat_transport, decider}` paths keep working.
pub use crate::chat_transport;
pub use crate::decider;

pub use chat_transport::ChatTransport;
pub use decider::Decider;
pub use heuristics::{
    extract_comment_tag, is_blank_or_plausible, is_malformed_response, model_name, strip_preamble,
    strip_think_block,
};
pub(crate) use transport::chat_complete_http_inner_async;

/// Trait for chat backends — sends messages and returns a response string.
///
/// Implemented by `LlmClient` (production) and test stubs.
pub trait ChatBackend: Send + Sync {
    fn chat_complete(&self, messages: &[ChatMessage]) -> Result<String, LlmError>;

    /// Async chat completion bound to an owned handle.
    ///
    /// Backends with a native async transport (notably `LlmClient`) override
    /// this to await without occupying a blocking thread. The default runs
    /// the sync implementation on the blocking pool, so every existing
    /// backend (including test stubs) gains an async entry without changing
    /// its implementation — an explicit blocking adapter, owned by the
    /// caller holding the concurrency budget. Cancellation drops the attempt
    /// (a still-running blocking thread is detached, never replayed).
    fn chat_complete_async_arc(
        self: Arc<Self>,
        messages: Vec<ChatMessage>,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<String, LlmError>> + Send + 'static>>
    where
        Self: 'static,
    {
        Box::pin(async move {
            let this = self;
            tokio::task::spawn_blocking(move || this.chat_complete(&messages))
                .await
                .map_err(|e| LlmError::Api(format!("blocking chat task failed: {e}")))?
        })
    }

    /// Async completion holding an owned capacity permit across the call.
    ///
    /// The default moves the permit into the blocking thread so timeout
    /// cancellation never releases capacity while the thread still runs.
    fn chat_complete_async_with_permit(
        self: Arc<Self>,
        messages: Vec<ChatMessage>,
        permit: tokio::sync::OwnedSemaphorePermit,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<String, LlmError>> + Send + 'static>>
    where
        Self: 'static,
    {
        Box::pin(async move {
            let this = self;
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                this.chat_complete(&messages)
            })
            .await
            .map_err(|e| LlmError::Api(format!("blocking chat task failed: {e}")))?
        })
    }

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

/// Facade over the split halves: [`ChatTransport`] (chat send-and-parse)
/// plus [`Decider`] (bounded judgments). Constructors and methods keep
/// their pre-split signatures and delegate field-for-field.
#[derive(Clone)]
pub struct LlmClient {
    /// Chat send-and-parse half (endpoint, model, config, queue).
    pub chat: ChatTransport,
    /// Bounded-judgment half (redaction transport, decide backend).
    pub decider: Decider,
}

impl LlmClient {
    /// Builds the decide half from the chat half's resolved values.
    fn from_chat(chat: ChatTransport) -> Self {
        let decider = Decider {
            api_base: chat.api_base.clone(),
            model: chat.model.clone(),
            config: chat.config.clone(),
            decision_transport: crate::decision::DecisionTransport::local_only(),
            decide_backend: None,
        };
        Self { chat, decider }
    }

    #[must_use]
    pub fn new(api_base: &str, model: &str) -> Self {
        Self::from_chat(ChatTransport::new(api_base, model))
    }

    /// Decision-ready client: pairs a model name with a decide backend
    /// atomically, so bulk rendering can never read a model the backend
    /// was not built for. Single home for a pairing previously done by
    /// hand in two statements across doctests and call sites.
    #[must_use]
    pub fn deciding(
        api_base: &str,
        model: &str,
        backend: Arc<dyn crate::decision::DecideBackend>,
    ) -> Self {
        let mut client = Self::new(api_base, model);
        client.decider.decide_backend = Some(backend);
        client
    }

    /// Decision-ready client sharing one transport between the Decider
    /// and the backend: both ends redact through the same policy, so the
    /// request is scrubbed exactly once (the backend trusts the flag the
    /// Decider sets). Prefer this over hand-pairing when the backend posts
    /// through the same redaction boundary as the Decider.
    #[must_use]
    pub fn deciding_with_transport(
        api_base: &str,
        model: &str,
        transport: crate::decision::DecisionTransport,
        backend: std::sync::Arc<dyn crate::decision::DecideBackend>,
    ) -> Self {
        let mut client = Self::new(api_base, model);
        client.decider.decision_transport = transport;
        client.decider.decide_backend = Some(backend);
        client
    }

    /// Attaches a pre-built `LlmRequestQueue` (worker pool) and a fully
    /// resolved `LlmConfig` (think flag, debug, show_prompts, timeout).
    #[must_use]
    pub fn with_queue_and_config(queue: Arc<LlmRequestQueue>, config: LlmConfig) -> Self {
        Self::from_chat(ChatTransport::with_queue_and_config(queue, config))
    }

    #[must_use]
    pub fn with_config(config: LlmConfig) -> Self {
        Self::from_chat(ChatTransport::with_config(config))
    }

    /// Model name sent on every request.
    pub fn model(&self) -> &str {
        self.chat.model()
    }

    /// Resolved client config.
    pub fn config(&self) -> &LlmConfig {
        self.chat.config()
    }

    /// Native async chat completion; see [`ChatTransport::chat_complete_async`].
    pub async fn chat_complete_async(&self, messages: &[ChatMessage]) -> Result<String, LlmError> {
        self.chat.chat_complete_async(messages).await
    }

    /// Async chat completion with per-call extras; see
    /// [`ChatTransport::chat_complete_with_extras_async`].
    pub async fn chat_complete_with_extras_async(
        &self,
        messages: &[ChatMessage],
        extras: &serde_json::Value,
    ) -> Result<String, LlmError> {
        self.chat
            .chat_complete_with_extras_async(messages, extras)
            .await
    }

    /// Sync adapter for `chat_complete_async`.
    pub fn chat_complete(&self, messages: &[ChatMessage]) -> Result<String, LlmError> {
        self.chat.chat_complete(messages)
    }

    /// Sync adapter for `chat_complete_with_extras_async`.
    pub fn chat_complete_with_extras(
        &self,
        messages: &[ChatMessage],
        extras: &serde_json::Value,
    ) -> Result<String, LlmError> {
        self.chat.chat_complete_with_extras(messages, extras)
    }

    /// Native-async bounded judgment over a rendered `Question`; see
    /// [`Decider::decide_async`].
    pub async fn decide_async(
        &self,
        question: &crate::decision::Question<'_>,
    ) -> Result<crate::decision::Decision, crate::decision::DecisionError> {
        self.decider.decide_async(question).await
    }

    /// Owned-parts decide seam; see [`Decider::decide_prompt`].
    pub async fn decide_prompt(
        &self,
        prompt: String,
        candidates: Vec<String>,
        kind: crate::decision::DecisionKind,
        version: u64,
        timeout: std::time::Duration,
    ) -> Result<crate::decision::Decision, crate::decision::DecisionError> {
        self.decider
            .decide_prompt(prompt, candidates, kind, version, timeout)
            .await
    }

    /// Owned-parts decide seam with descriptions; see
    /// [`Decider::decide_prompt_with_descriptions`].
    pub async fn decide_prompt_with_descriptions(
        &self,
        prompt: String,
        candidates: Vec<String>,
        descriptions: Vec<String>,
        kind: crate::decision::DecisionKind,
        version: u64,
        timeout: std::time::Duration,
    ) -> Result<crate::decision::Decision, crate::decision::DecisionError> {
        self.decider
            .decide_prompt_with_descriptions(
                prompt,
                candidates,
                descriptions,
                kind,
                version,
                timeout,
            )
            .await
    }

    /// One judgment over an owned request; see [`Decider::decide_request`].
    pub async fn decide_request(
        &self,
        request: crate::decision::DecideRequest,
    ) -> Result<crate::decision::Decision, crate::decision::DecisionError> {
        self.decider.decide_request(request).await
    }

    /// Batch judgments; see [`Decider::decide_batch_requests`].
    pub async fn decide_batch_requests(
        &self,
        requests: Vec<crate::decision::DecideRequest>,
        abort: Option<fluent_concurrency::stream::StreamAbort>,
    ) -> Vec<Result<crate::decision::Decision, crate::decision::DecisionError>> {
        self.decider.decide_batch_requests(requests, abort).await
    }

    /// Capability probe; see [`Decider::probe_decision_support`].
    pub async fn probe_decision_support(
        &self,
    ) -> Result<crate::decision::DecisionProbe, crate::decision::DecisionError> {
        self.decider.probe_decision_support().await
    }
}

impl ChatBackend for LlmClient {
    fn chat_complete(&self, messages: &[ChatMessage]) -> Result<String, LlmError> {
        self.chat.chat_complete(messages)
    }

    fn chat_complete_with_extras(
        &self,
        messages: &[ChatMessage],
        extras: &serde_json::Value,
    ) -> Result<String, LlmError> {
        self.chat.chat_complete_with_extras(messages, extras)
    }

    /// Native async path: no blocking thread, no bridge.
    fn chat_complete_async_arc(
        self: Arc<Self>,
        messages: Vec<ChatMessage>,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<String, LlmError>> + Send + 'static>>
    where
        Self: 'static,
    {
        Box::pin(async move { self.chat.chat_complete_async(&messages).await })
    }

    /// Native permit-aware path: the permit drops with the HTTP future.
    fn chat_complete_async_with_permit(
        self: Arc<Self>,
        messages: Vec<ChatMessage>,
        permit: tokio::sync::OwnedSemaphorePermit,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<String, LlmError>> + Send + 'static>>
    where
        Self: 'static,
    {
        Box::pin(async move {
            let _permit = permit;
            self.chat.chat_complete_async(&messages).await
        })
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
///
/// I/O boundary: this bridge is for synchronous I/O drivers that run
/// OUTSIDE `WvrWorkUnit` supervision (`ChatTransport`/`Decider` sync adapters,
/// embedding providers). It MUST NOT be called inside
/// `WvrWorkUnit::execute()` — `execute` is a pure function of `(&self,
/// &WorkContext)` and blocking there defeats the supervisor's
/// timeout/retry invariants (see the `WvrWorkUnit` purity contract).
pub fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    common_core::runtime::block_on(fut)
}

/// Shared-runtime bridge for concurrent sync callers.
/// Delegates to `common_core::runtime::block_on_shared`.
pub fn block_on_shared<F: std::future::Future>(fut: F) -> F::Output {
    common_core::runtime::block_on_shared(fut)
}

/// Checked bridge refusing ambiguous current-thread contexts.
/// Delegates to `common_core::runtime::block_on_checked`.
pub fn block_on_checked<F: std::future::Future>(
    fut: F,
) -> Result<F::Output, common_core::runtime::BridgeError> {
    common_core::runtime::block_on_checked(fut)
}

/// Explicit blocking-thread boundary.
/// Delegates to `common_core::runtime::block_on_blocking_thread`.
pub fn block_on_blocking_thread<F: std::future::Future>(
    fut: F,
) -> Result<F::Output, common_core::runtime::BridgeError> {
    common_core::runtime::block_on_blocking_thread(fut)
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
///
/// Bounded: honors the `LlmConfig` per-attempt default budget (2s) via
/// `block_on`, so a stalled server surfaces `LlmError::Http("request timed
/// out …")` instead of hanging forever. Previously this path passed
/// `Duration::ZERO` (timeout disabled) — the unbounded legacy behavior is
/// gone; use `chat_complete_http_async` directly for a custom budget.
pub fn chat_complete_http(
    api_base: &str,
    messages: &[ChatMessage],
    model: &str,
    think: Option<bool>,
    extra_body_params: Option<&serde_json::Value>,
    debug: bool,
    show_prompts: bool,
) -> Result<String, LlmError> {
    // Bounded to the `PerAttemptTimeout` default (2s): the free-function
    // sync adapter carries no config, so it pins the same budget the
    // `LlmConfig` builder defaults to instead of disabling the timeout.
    let fut = chat_complete_http_async(
        api_base,
        messages,
        model,
        think,
        crate::timeouts::PerAttemptTimeout::DURATION,
        extra_body_params,
        debug,
        show_prompts,
    );
    block_on(fut)
}

#[cfg(test)]
#[path = "../tests/client.rs"]
mod tests;
