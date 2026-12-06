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

/// Backend-specific input limits at the chat wire boundary: the
/// single-token distribution carries at most `MAX_DECISION_OPTIONS`
/// top logprobs, so a larger ballot cannot discriminate and a wholly
/// empty ballot names nothing. Native backends declare their own cap
/// via `DecideBackend::max_options`; the chat adapter enforces its own
/// here, never a universal cap on a capable backend.
fn validate_chat_request(
    request: &crate::decision::DecideRequest,
) -> Result<(), crate::decision::DecisionError> {
    use crate::decision::{DecisionError, DecisionKind, MAX_DECISION_OPTIONS};
    let n = request.options.len();
    match request.kind {
        DecisionKind::Choice => {
            if n == 0 {
                return Err(DecisionError::Rejected(
                    "choice needs at least one option".to_string(),
                ));
            }
            if n > MAX_DECISION_OPTIONS {
                return Err(DecisionError::Rejected(format!(
                    "choice ballot holds {n} options, max {MAX_DECISION_OPTIONS}: route hierarchically"
                )));
            }
        }
        DecisionKind::Score => {
            if n < 2 {
                return Err(DecisionError::Rejected(
                    "score needs at least two rungs".to_string(),
                ));
            }
            if n > MAX_DECISION_OPTIONS {
                return Err(DecisionError::Rejected(format!(
                    "score ballot holds {n} rungs, max {MAX_DECISION_OPTIONS}: route hierarchically"
                )));
            }
        }
        DecisionKind::Noul => {
            // The chat decoder answers fixed Yes/No; an empty ballot is
            // the legacy probe shape, an explicit Yes/No ballot is the
            // spec shape — anything else names labels the decoder never
            // emits.
            if n != 0
                && !(n == 2
                    && request
                        .options
                        .iter()
                        .any(|o| o.label.eq_ignore_ascii_case("yes"))
                    && request
                        .options
                        .iter()
                        .any(|o| o.label.eq_ignore_ascii_case("no")))
            {
                return Err(DecisionError::Rejected(
                    "noul options must be empty or exactly Yes,No".to_string(),
                ));
            }
        }
    }
    Ok(())
}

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

fn check_backend_max_options(
    backend: &dyn crate::decision::DecideBackend,
    request: &crate::decision::DecideRequest,
) -> Result<(), crate::decision::DecisionError> {
    if let Some(max) = backend.max_options()
        && request.options.len() > max
    {
        return Err(crate::decision::DecisionError::Rejected(format!(
            "ballot holds {} options, backend max {max}",
            request.options.len()
        )));
    }
    Ok(())
}

/// Scatter a backend batch back to request positions. A length mismatch is
/// a contract violation, never an index: fail every sent request closed so
/// a short or padded batch cannot panic or poison a caller-owned cache.
fn scatter_batch(
    batch: Vec<Result<crate::decision::Decision, crate::decision::DecisionError>>,
    valid_indices: &[usize],
    outcomes: &mut [Option<Result<crate::decision::Decision, crate::decision::DecisionError>>],
) {
    use crate::decision::DecisionError;
    if batch.len() != valid_indices.len() {
        let error = DecisionError::Decode(format!(
            "decision backend returned {} outcomes for {} requests",
            batch.len(),
            valid_indices.len()
        ));
        for &index in valid_indices {
            outcomes[index] = Some(Err(error.clone()));
        }
        return;
    }
    for (position, outcome) in batch.into_iter().enumerate() {
        outcomes[valid_indices[position]] = Some(outcome);
    }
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
        let request = crate::decision::bulk::build_request_from_spec(
            &self.model,
            question.spec,
            question.state,
            question.question,
        )?;
        self.decide_request(request).await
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
            instructions: String::new(),
            redacted: false,
            prompt,
            state: String::new(),
            question: String::new(),
            question_id: String::new(),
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
    ///     instructions: String::new(),
    ///     redacted: false,
    ///     prompt: "hi".to_string(),
    ///     state: "st".to_string(),
    ///     question: "hi".to_string(),
    ///     question_id: "intent".to_string(),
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
        // Ballot labels are identity, so the configured hook must leave
        // them unchanged; otherwise the send would either leak the label
        // or silently discriminate a different ballot. Fail closed first.
        self.decision_transport
            .validate_ballot_stability(&request)?;
        let question_id = request.question_id.clone();
        // Backend path owns its endpoint policy: redact here (defense in
        // depth, stable labels preserved), then delegate. The sender's
        // gate and audit live at its own POST — never a Decider pre-check
        // against a different URL, and never a fictitious URL as a grant
        // for in-process trusted backends. Backend-specific input limits
        // apply at this wire boundary before any send.
        if let Some(backend) = &self.decide_backend {
            check_backend_max_options(backend.as_ref(), &request)?;
            self.decision_transport.redact_request(&mut request);
            request.redacted = true;
            let mut decision = backend.decide(request).await?;
            decision.question_id = question_id;
            return Ok(decision);
        }
        // Chat path: the Decider is the sender, so its endpoint policy
        // applies once here, before network I/O. The owned request's
        // model rides through (pool scheduling never reconstructs it);
        // an empty model falls back to the client's configured model.
        let model = if request.model.is_empty() {
            self.model.clone()
        } else {
            request.model.clone()
        };
        validate_chat_request(&request)?;
        let prepared = self.decision_transport.prepare(
            &self.api_base,
            &model,
            std::mem::take(&mut request.prompt),
        )?;
        // Capture audit facts before `prepared.text` moves into the message.
        let audit_model = model.clone();
        let audit_host = crate::url::extract_host(&self.api_base).to_string();
        let audit_bytes = prepared.text.len();
        let audit_each_retry = prepared.audited;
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
            &model,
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
        // One audit per attempted send, including retries: the gate above
        // audited the first attempt; retries audit here with fresh IDs.
        // Loopback never audits (prepared.audited is false).
        let audit_transport = self.decision_transport.clone();
        let attempts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let value = common_core::retry::retry_async(3, 100, 50, LlmError::is_retryable, || {
            let url = &url;
            let body = &body;
            let model = &model;
            let attempts = std::sync::Arc::clone(&attempts);
            let audit_transport = &audit_transport;
            let audit_model = &audit_model;
            let audit_host = &audit_host;
            async move {
                let n = attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                if n > 1 && audit_each_retry {
                    audit_transport.audit_send(audit_model, audit_host.clone(), audit_bytes);
                }
                post_chat_json_async(url, body, timeout, model).await
            }
        })
        .await
        .map_err(DecisionError::from)?;
        let latency_ms = start.elapsed().as_millis() as u64;
        let option_refs: Vec<&str> = candidates.iter().map(String::as_str).collect();
        let mut decision = match kind {
            DecisionKind::Choice => {
                crate::decision::decode_choice(&value, &option_refs, &model, version)?
            }
            DecisionKind::Score => {
                crate::decision::decode_score(&value, &option_refs, &model, version)?
            }
            DecisionKind::Noul => crate::decision::decode_noul(&value, &model, version)?,
        };
        // Wire sizes for the call that produced this decision, so sync
        // callers read telemetry off the decision, not audit sinks.
        decision.request_bytes = Some(serde_json::to_string(&body).map_or(0, |s| s.len()));
        decision.response_bytes = Some(serde_json::to_string(&value).map_or(0, |s| s.len()));
        decision.latency_ms = latency_ms;
        decision.question_id = question_id;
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
        let request_ids: Vec<String> = requests.iter().map(|r| r.question_id.clone()).collect();
        let mut outcomes: Vec<Option<Result<crate::decision::Decision, DecisionError>>> =
            (0..requests.len()).map(|_| None).collect();
        let mut valid_indices: Vec<usize> = Vec::new();
        let mut scrubbed: Vec<crate::decision::DecideRequest> = Vec::new();
        for (index, mut request) in requests.into_iter().enumerate() {
            if let Err(error) = self.decision_transport.validate_ballot_stability(&request) {
                outcomes[index] = Some(Err(error));
                continue;
            }
            if let Err(error) = check_backend_max_options(backend.as_ref(), &request) {
                outcomes[index] = Some(Err(error));
                continue;
            }
            self.decision_transport.redact_request(&mut request);
            request.redacted = true;
            valid_indices.push(index);
            scrubbed.push(request);
        }
        if !scrubbed.is_empty() {
            let batch = match abort {
                None => backend.decide_batch(scrubbed).await,
                Some(signal) => {
                    let want = scrubbed.len();
                    tokio::select! {
                        outcomes = backend.decide_batch(scrubbed) => outcomes,
                        () = signal.cancelled() => {
                            (0..want)
                                .map(|_| {
                                    Err(DecisionError::Unavailable(
                                        "bulk submit canceled".to_string(),
                                    ))
                                })
                                .collect()
                        }
                    }
                }
            };
            scatter_batch(batch, &valid_indices, &mut outcomes);
        }
        for (index, slot) in outcomes.iter_mut().enumerate() {
            if let Some(Ok(decision)) = slot.as_mut() {
                decision.question_id.clone_from(&request_ids[index]);
            }
        }
        outcomes
            .into_iter()
            .map(|slot| {
                slot.unwrap_or_else(|| {
                    Err(DecisionError::Decode(
                        "missing decision slot after backend batch".to_string(),
                    ))
                })
            })
            .collect()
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
        let (host, remote) = self.decision_transport.check_endpoint(&self.api_base)?;
        if remote {
            let prompt_len = "Reply with only the letter A.".len();
            self.decision_transport
                .audit_send(&self.model, host, prompt_len);
        }
        if let Some(backend) = &self.decide_backend
            && !backend.is_local_trusted()
        {
            match backend.probe(&self.model).await? {
                Some(native) => return Ok(native),
                None => {
                    return Err(DecisionError::Rejected(
                        "decision backend owns probing; chat-style probe refused".to_string(),
                    ));
                }
            }
        }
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
