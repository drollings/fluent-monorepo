//! Decide half of [`crate::client::LlmClient`]: the bounded-judgment seam
//! over a rendered question (logprobs-over-chat adapter or a configured
//! [`DecideBackend`](crate::decision::DecideBackend)).
//!
//! Split out of `client.rs` so the facade keeps the public surface only.
//! Field names are unchanged from the pre-split client, so method bodies
//! moved verbatim. The decide path reads only the decide-relevant config
//! subset (`model`, `think`, `timeout`, `extra_body_params`); the full
//! `LlmConfig` is carried so the facade's `config()` view stays coherent.
//! It deliberately bypasses any attached `LlmRequestQueue`: queue handlers
//! return content only and drop the `logprobs` the decoders need.

use std::sync::Arc;

use crate::protocol::{ChatMessage, LlmConfig, LlmError};

use crate::client::transport::{merge_extra_params, post_chat_json_async};

/// Bounded-judgment seam: redaction transport plus optional decide backend.
///
/// `api_base`/`model`/`config` mirror the chat half's resolved values;
/// post-construction mutation is limited to `decision_transport` and
/// `decide_backend` (test/scripted-backend injection).
pub struct Decider {
    /// Trimmed chat-completions base URL (no trailing `/`).
    pub api_base: String,
    /// Model name sent on every request.
    pub model: String,
    /// Resolved config; the decide path reads `think`, `timeout`, and
    /// `extra_body_params` only.
    pub config: LlmConfig,
    /// Redaction boundary applied before every judgment.
    pub decision_transport: crate::decision::DecisionTransport,
    /// Optional multi-question backend; `None` uses the logprobs adapter.
    pub decide_backend: Option<Arc<dyn crate::decision::DecideBackend>>,
}

impl Clone for Decider {
    fn clone(&self) -> Self {
        Self {
            api_base: self.api_base.clone(),
            model: self.model.clone(),
            config: self.config.clone(),
            decision_transport: self.decision_transport.clone(),
            decide_backend: self.decide_backend.clone(),
        }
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

impl Decider {
    /// Native-async bounded judgment over a rendered `Question`.
    ///
    /// Routes through the configured `DecideBackend` when one is set,
    /// else the logprobs-over-chat adapter. Bypasses an attached
    /// `LlmRequestQueue`: queue handlers return content only and drop the
    /// `logprobs` the decoder needs. Pure render/decode/policy steps stay
    /// in `decision::wvr`; no I/O ever lives in `WvrWorkUnit::execute`.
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
        let labels = spec.options();
        let descriptions = spec.descriptions();
        debug_assert!(
            descriptions.is_empty() || descriptions.len() == labels.len(),
            "validated specs pair every option with a description"
        );
        self.decide_request(DecideRequest {
            prompt: question.render(),
            state: question.state.to_string(),
            question: question.question.to_string(),
            options: labels
                .into_iter()
                .enumerate()
                .map(|(i, label)| DecisionOption {
                    description: descriptions.get(i).cloned().unwrap_or_default(),
                    label,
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
        self.decide_prompt_with_descriptions(prompt, candidates, Vec::new(), kind, version, timeout)
            .await
    }

    /// Owned-parts decide seam with per-option descriptions for native
    /// endpoints: `descriptions[i]` rides with `candidates[i]` when the
    /// lengths match, and a length mismatch is a loud `Rejected` (never a
    /// silent shift). Empty descriptions behave exactly like
    /// `decide_prompt`.
    pub async fn decide_prompt_with_descriptions(
        &self,
        prompt: String,
        candidates: Vec<String>,
        descriptions: Vec<String>,
        kind: crate::decision::DecisionKind,
        version: u64,
        timeout: std::time::Duration,
    ) -> Result<crate::decision::Decision, crate::decision::DecisionError> {
        use crate::decision::{DecideRequest, DecisionError, DecisionOption};
        if !descriptions.is_empty() && descriptions.len() != candidates.len() {
            return Err(DecisionError::Rejected(format!(
                "descriptions count ({}) must match candidates count ({})",
                descriptions.len(),
                candidates.len()
            )));
        }
        self.decide_request(DecideRequest {
            prompt,
            state: String::new(),
            question: String::new(),
            options: candidates
                .into_iter()
                .enumerate()
                .map(|(i, label)| DecisionOption {
                    description: descriptions.get(i).cloned().unwrap_or_default(),
                    label,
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
            self.decision_transport.redact_request(&mut request);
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
    /// The sequential fallback is deliberate: the logprobs adapter needs
    /// the raw response JSON while pool handlers return content only. For
    /// bounded concurrent fan-out without a native endpoint, use the
    /// pool-backed `decide_all` / `DecidePool` in `bulk` (or
    /// `DecideBackend::decide_batch_concurrent` for an unbounded join).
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
            // Sequential, never pool fan-out: the logprobs adapter above
            // needs the raw response JSON, while pool/queue handlers return
            // content only and drop `logprobs`. Callers that want
            // concurrency use `DecidePool` around `decide_prompt`.
            // Each request redacts inside `decide_request`.
            let mut outcomes = Vec::with_capacity(requests.len());
            for request in requests {
                outcomes.push(self.decide_request(request).await);
            }
            return outcomes;
        };
        // Defense in depth: scrub every request through the redaction hook
        // before the backend sees it. Gating and audit stay at the backend's
        // own POST (one audit per send); loopback without a hook is identical.
        let scrubbed: Vec<crate::decision::DecideRequest> = requests
            .into_iter()
            .map(|mut request| {
                self.decision_transport.redact_request(&mut request);
                request
            })
            .collect();
        match abort {
            None => backend.decide_batch(scrubbed).await,
            Some(signal) => {
                tokio::select! {
                    outcomes = backend.decide_batch(scrubbed) => outcomes,
                    () = signal.cancelled() => {
                        vec![Err(DecisionError::Unavailable("bulk submit canceled".to_string()))]
                    }
                }
            }
        }
    }

    /// Capability probe: one 1token call reporting whether this endpoint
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
