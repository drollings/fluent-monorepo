//! Chat-transport half of [`crate::client::LlmClient`]: endpoint, model,
//! resolved config, and optional worker-pool queue plus the single
//! send-and-parse path (direct HTTP or queued) and its sync adapters.
//!
//! Split out of `client.rs` so the facade keeps the public surface only.
//! Field names are unchanged from the pre-split client, so method bodies
//! moved verbatim.

use std::sync::Arc;

use crate::protocol::{ChatMessage, LlmConfig, LlmError, LlmRequestQueue};

use crate::client::transport::merge_extra_params;
use crate::client::{ChatBackend, block_on, chat_complete_http_async};

/// Sends chat completions: direct HTTP or through a worker-pool queue.
#[derive(Clone)]
pub struct ChatTransport {
    /// Trimmed chat-completions base URL (no trailing `/`).
    pub api_base: String,
    /// Model name sent on every request.
    pub model: String,
    /// Resolved config (think flag, timeout, extra body params, ...).
    pub config: LlmConfig,
    /// Optional worker pool; `None` sends directly over HTTP.
    pub queue: Option<Arc<LlmRequestQueue>>,
}

impl ChatTransport {
    #[must_use]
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
        }
    }

    /// Attaches a pre-built `LlmRequestQueue` (worker pool) and a fully
    /// resolved `LlmConfig` (think flag, debug, show_prompts, timeout).
    #[must_use]
    pub fn with_queue_and_config(queue: Arc<LlmRequestQueue>, config: LlmConfig) -> Self {
        let api_base = config.api_url.trim_end_matches('/').to_string();
        let model = config.model.clone();
        Self {
            api_base,
            model,
            config,
            queue: Some(queue),
        }
    }

    #[must_use]
    pub fn with_config(config: LlmConfig) -> Self {
        let api_base = config.api_url.trim_end_matches('/').to_string();
        let model = config.model.clone();
        Self {
            api_base,
            model,
            config,
            queue: None,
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
    /// of the transport's configured `extra_body_params`. This is the seam that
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
    /// on top of the transport's configured `extra_body_params`; `None` sends the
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
        let transport = self.clone();
        let messages = messages.to_vec();
        block_on(transport.chat_complete_async(&messages))
    }

    /// Sync adapter for `chat_complete_with_extras_async` — the per-call
    /// extras seam for synchronous callers (e.g. the classifier stage).
    pub fn chat_complete_with_extras(
        &self,
        messages: &[ChatMessage],
        extras: &serde_json::Value,
    ) -> Result<String, LlmError> {
        let transport = self.clone();
        let messages = messages.to_vec();
        let extras = extras.clone();
        block_on(transport.chat_complete_with_extras_async(&messages, &extras))
    }
}

impl ChatBackend for ChatTransport {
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

    fn chat_complete_async_arc(
        self: Arc<Self>,
        messages: Vec<ChatMessage>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<String, LlmError>> + Send + 'static>,
    >
    where
        Self: 'static,
    {
        Box::pin(async move { self.chat_complete_async(&messages).await })
    }

    fn chat_complete_async_with_permit(
        self: Arc<Self>,
        messages: Vec<ChatMessage>,
        permit: tokio::sync::OwnedSemaphorePermit,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<String, LlmError>> + Send + 'static>,
    >
    where
        Self: 'static,
    {
        Box::pin(async move {
            let _permit = permit;
            self.chat_complete_async(&messages).await
        })
    }
}
