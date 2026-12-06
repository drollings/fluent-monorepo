//! Native `/v1/systemone` decision transport.
//!
//! The endpoint is a bounded classifier, not a text generator: it accepts a
//! shared `state` plus named `questions` of type `choice`, `score`, or
//! `noul`, and returns probabilities/confidence. This backend maps that
//! wire shape onto the existing `DecideBackend` seam so decision points never
//! send chat-completion JSON to a non-generative model. `/v1/decision` is
//! out of scope: no alias, no second backend.

use std::future::Future;
use std::pin::Pin;
use std::time::Instant;

use serde_json::{Value, json};

use crate::decision::backend::{BatchFuture, DecideBackend, DecideRequest};
use crate::decision::transport::DecisionTransport;
use crate::decision::{Decision, DecisionError, DecisionKind, DecisionProbe};

/// Score criteria wire dialect: the canonical shape this backend has
/// always sent, plus the legacy value/label compatibility shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScoreWireSchema {
    /// `criteria: [{score, description}]` (and legend entries keyed the
    /// same way).
    #[default]
    Canonical,
    /// `criteria: [{value, label}]` for endpoints that speak the legacy
    /// value/label shape. Responses parse either key spelling.
    ValueLabel,
}

/// Tuning for [`SystemOneBackend`]: bounded concurrency, retry budget,
/// probe question kind, and score wire dialect.
#[derive(Debug, Clone, bon::Builder)]
pub struct SystemOneConfig {
    /// Cap on concurrent distinct-state group POSTs (default 8).
    #[builder(default = 8)]
    pub max_concurrent_groups: usize,
    /// Total POST attempts per group, first try included (default 2).
    #[builder(default = 2)]
    pub max_attempts: u32,
    /// Question kind for [`SystemOneBackend::probe`] (default Noul).
    #[builder(default = crate::decision::DecisionKind::Noul)]
    pub probe_kind: crate::decision::DecisionKind,
    /// Score criteria wire dialect (default Canonical).
    #[builder(default = ScoreWireSchema::Canonical)]
    pub score_schema: ScoreWireSchema,
}

/// One guarded POST round trip: the parsed body plus the wire byte
/// sizes that produced the decision.
struct PostOutcome {
    body: Value,
    request_bytes: usize,
    response_bytes: usize,
}

/// Native systemone decision backend.
#[derive(Clone)]
pub struct SystemOneBackend {
    base_url: String,
    transport: DecisionTransport,
    config: SystemOneConfig,
    limiter: std::sync::Arc<fluent_concurrency::pool::Limiter>,
    normalized_endpoint: String,
}

impl std::fmt::Debug for SystemOneBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SystemOneBackend")
            .field("base_url", &self.base_url)
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl SystemOneBackend {
    /// Build a backend for one endpoint. The endpoint must be loopback unless
    /// the caller installs an explicit remote transport.
    #[must_use]
    pub fn new(base_url: impl Into<String>, transport: DecisionTransport) -> Self {
        let base_url = base_url.into();
        let normalized_endpoint = Self::endpoint(&base_url);
        Self {
            base_url,
            transport,
            config: SystemOneConfig::builder().build(),
            limiter: std::sync::Arc::new(fluent_concurrency::pool::Limiter::new(
                SystemOneConfig::builder()
                    .build()
                    .max_concurrent_groups
                    .max(1),
            )),
            normalized_endpoint,
        }
    }

    /// Build a backend with explicit tuning (same semantics as
    /// [`new`](Self::new); see [`SystemOneConfig`] for the defaults).
    #[must_use]
    pub fn with_config(
        base_url: impl Into<String>,
        transport: DecisionTransport,
        config: SystemOneConfig,
    ) -> Self {
        let base_url = base_url.into();
        let normalized_endpoint = Self::endpoint(&base_url);
        let limiter = std::sync::Arc::new(fluent_concurrency::pool::Limiter::new(
            config.max_concurrent_groups.max(1),
        ));
        Self {
            base_url,
            transport,
            config,
            limiter,
            normalized_endpoint,
        }
    }

    /// Native endpoint URL, accepting both `host` and `host/v1` bases.
    /// Single home is `crate::url::systemone_url`; this stays
    /// byte-identical through delegation.
    #[must_use]
    pub fn endpoint(base_url: &str) -> String {
        crate::url::systemone_url(base_url)
    }

    async fn post(&self, requests: &[DecideRequest]) -> Result<PostOutcome, DecisionError> {
        if requests.is_empty() {
            return Err(DecisionError::Rejected("empty decision batch".to_string()));
        }
        // Direct backend callers bypass `Decider`; reject a label the hook
        // would rewrite before any POST, never send it verbatim.
        for request in requests {
            self.transport.validate_ballot_stability(request)?;
        }
        // Scrub clones so direct backend callers that bypass Decider still
        // redact; requests already scrubbed by the same policy carry its
        // identity and are not scrubbed twice. A hookless Decider leaves
        // requests unmarked, so a backend with a configured hook still
        // scrubs (no silent PII bypass). Ballot labels are preserved by
        // `redact_request` (identity, never scrubbed), so the wire ballot
        // matches the requested one.
        let policy = self.transport.policy_id();
        let scrubbed: Vec<DecideRequest> = requests
            .iter()
            .cloned()
            .map(|mut request| {
                if policy != 0 && request.redacted_policy != Some(policy) {
                    self.transport.redact_request(&mut request);
                }
                request
            })
            .collect();
        let first = &scrubbed[0];
        // Endpoint policy applies once, before network I/O.
        let (host, remote) = self.transport.check_endpoint(&self.base_url)?;
        let body = batch_body_with_schema(&first.state, &scrubbed, self.config.score_schema);
        let sent_bytes = serde_json::to_vec(&body).map_or(0, |bytes| bytes.len());
        let url = Self::endpoint(&self.base_url);
        let timeout = first.timeout.max(std::time::Duration::from_millis(1));
        let max_attempts = self.config.max_attempts.max(1);
        // One audit per attempted send, including retries: each attempt
        // gets its own call id. Loopback never audits.
        let outcome = common_core::retry::retry_async(
            max_attempts,
            100,
            50,
            DecisionError::is_retryable,
            || async {
                if remote {
                    self.transport
                        .audit_send(&first.model, host.clone(), sent_bytes);
                }
                let response = common_core::http::shared_http_client()
                    .post(&url)
                    .timeout(timeout)
                    .json(&body)
                    .send()
                    .await
                    .map_err(|error| DecisionError::Unavailable(error.to_string()))?;
                let status = response.status();
                if status == reqwest::StatusCode::NOT_IMPLEMENTED
                    || status == reqwest::StatusCode::METHOD_NOT_ALLOWED
                {
                    return Err(DecisionError::Rejected(
                        "systemone endpoint unsupported (model is not a decision model)"
                            .to_string(),
                    ));
                }
                if status.is_server_error() {
                    return Err(DecisionError::Unavailable(format!(
                        "systemone HTTP {status}"
                    )));
                }
                if !status.is_success() {
                    return Err(DecisionError::Rejected(format!("systemone HTTP {status}")));
                }
                let text = response
                    .text()
                    .await
                    .map_err(|error| DecisionError::Unavailable(error.to_string()))?;
                Ok((text, sent_bytes))
            },
        )
        .await?;
        let (text, sent) = outcome;
        let response_bytes = text.len();
        let value: Value = serde_json::from_str(&text)
            .map_err(|error| DecisionError::Decode(format!("systemone body: {error}")))?;
        Ok(PostOutcome {
            body: value,
            request_bytes: sent,
            response_bytes,
        })
    }
}

impl DecideBackend for SystemOneBackend {
    fn max_options(&self) -> Option<usize> {
        None
    }

    fn decide(
        &self,
        request: DecideRequest,
    ) -> Pin<Box<dyn Future<Output = Result<Decision, DecisionError>> + Send + '_>> {
        Box::pin(async move {
            let started = Instant::now();
            let outcome = self.post(std::slice::from_ref(&request)).await?;
            let answer = outcome
                .body
                .get("answers")
                .and_then(|answers| answers.get("q1"))
                .ok_or_else(|| DecisionError::Decode("missing answers.q1".to_string()))?;
            let mut decision =
                decision_from_answer(answer, &request, started.elapsed().as_millis() as u64)?;
            decision.request_bytes = Some(outcome.request_bytes);
            decision.response_bytes = Some(outcome.response_bytes);
            Ok(decision)
        })
    }

    fn cache_identity(&self) -> Option<&str> {
        Some(&self.normalized_endpoint)
    }

    fn probe(
        &self,
        model: &str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<DecisionProbe>, DecisionError>> + Send + '_>>
    {
        let backend = self;
        let model = model.to_string();
        Box::pin(async move {
            match backend.probe_native(&model).await {
                SystemOneSupport::Supported => Ok(Some(DecisionProbe {
                    logprobs: true,
                    top_entries: 10,
                    reasoning_hijack: false,
                })),
                SystemOneSupport::Unsupported { .. } => Ok(Some(DecisionProbe {
                    logprobs: false,
                    top_entries: 0,
                    reasoning_hijack: false,
                })),
                // Transport failure is `Unavailable`, never a hijack-positive
                // probe: callers must not read an outage as reasoning hijack.
                SystemOneSupport::Unreachable { reason } => Err(DecisionError::Unavailable(reason)),
            }
        })
    }

    fn decide_batch(&self, requests: Vec<DecideRequest>) -> BatchFuture<'_> {
        Box::pin(async move {
            if requests.is_empty() {
                return Vec::new();
            }
            let mut groups: Vec<Vec<(usize, DecideRequest)>> = Vec::new();
            for (index, request) in requests.into_iter().enumerate() {
                let mut target: Option<usize> = None;
                for (gi, group) in groups.iter().enumerate() {
                    let first = &group[0].1;
                    if first.state == request.state
                        && first.model == request.model
                        && first.timeout == request.timeout
                    {
                        target = Some(gi);
                        break;
                    }
                }
                match target {
                    Some(gi) => groups[gi].push((index, request)),
                    None => groups.push(vec![(index, request)]),
                }
            }
            let total: usize = groups.iter().map(Vec::len).sum();
            // Distinct-state groups run concurrently under the limiter so
            // large fan-outs cannot flood the server; slot order is
            // preserved by decoding back into the indexed slots.
            let rounds = futures_util::future::join_all(groups.iter().map(|group| {
                let backend = self;
                let wire: Vec<DecideRequest> =
                    group.iter().map(|(_, request)| request.clone()).collect();
                async move {
                    let started = Instant::now();
                    let outcome = backend
                        .limiter
                        .run(|| async move { backend.post(&wire).await })
                        .await;
                    (outcome, started.elapsed().as_millis() as u64)
                }
            }))
            .await;
            let mut slots: Vec<Option<Result<Decision, DecisionError>>> =
                (0..total).map(|_| None).collect();
            for (group, (outcome, elapsed)) in groups.iter().zip(rounds) {
                decode_group_answers(outcome, group, elapsed, &mut slots);
            }
            slots
                .into_iter()
                .map(|slot| {
                    slot.unwrap_or_else(|| {
                        Err(DecisionError::Decode(
                            "missing systemone answer slot".to_string(),
                        ))
                    })
                })
                .collect()
        })
    }
}

/// Native endpoint support, reported by [`SystemOneBackend::probe`].
/// A 501/405 means the model behind the endpoint cannot judge; that is
/// `Unsupported`, never a decode error. Transport failures are
/// `Unreachable` so callers do not cache a transient outage as permanent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemOneSupport {
    Supported,
    Unsupported { reason: String },
    Unreachable { reason: String },
}

impl SystemOneBackend {
    /// Probe native decision support with one minimal question of the
    /// configured [`SystemOneConfig::probe_kind`]. Reuses the guarded POST
    /// path; no second HTTP client.
    pub async fn probe(&self, model: &str) -> SystemOneSupport {
        self.probe_native(model).await
    }

    /// Probe with the configured kind spelled out (the [`DecideBackend`]
    /// seam delegates here).
    pub async fn probe_native(&self, model: &str) -> SystemOneSupport {
        let request = DecideRequest {
            instructions: String::new(),
            redacted_policy: None,
            prompt: "probe".to_string(),
            state: "probe".to_string(),
            question: String::new(),
            question_id: String::new(),
            options: Vec::new(),
            kind: self.config.probe_kind,
            version: 0,
            timeout: crate::timeouts::PerAttemptTimeout::DURATION,
            model: model.to_string(),
        };
        match self.post(std::slice::from_ref(&request)).await {
            Ok(_) => SystemOneSupport::Supported,
            Err(DecisionError::Rejected(reason)) => SystemOneSupport::Unsupported { reason },
            Err(error) => SystemOneSupport::Unreachable {
                reason: error.to_string(),
            },
        }
    }
}

/// Build the batched wire body. Pure and testable.
#[must_use]
pub fn batch_body(state: &str, requests: &[DecideRequest]) -> Value {
    batch_body_with_schema(state, requests, ScoreWireSchema::Canonical)
}

/// [`batch_body`] with an explicit score wire dialect.
#[must_use]
pub fn batch_body_with_schema(
    state: &str,
    requests: &[DecideRequest],
    schema: ScoreWireSchema,
) -> Value {
    let questions: serde_json::Map<String, Value> = requests
        .iter()
        .enumerate()
        .map(|(index, request)| (format!("q{}", index + 1), question_body(request, schema)))
        .collect();
    json!({
        "model": requests.first().map_or("", |request| request.model.as_str()),
        "state": state,
        "questions": questions,
    })
}

fn question_body(request: &DecideRequest, schema: ScoreWireSchema) -> Value {
    // Template delivery without state duplication: the spec renderer
    // carries `prompt_template` + `question` in `instructions` (never the
    // shared state, which rides top-level). Legacy raw callers leave it
    // empty and fall back to `question`, then `prompt`.
    let instructions = if !request.instructions.trim().is_empty() {
        request.instructions.clone()
    } else if !request.question.trim().is_empty() {
        request.question.clone()
    } else {
        request.prompt.clone()
    };
    match request.kind {
        DecisionKind::Choice => {
            let options: Vec<&str> = request
                .options
                .iter()
                .map(|option| option.label.as_str())
                .collect();
            let criteria: serde_json::Map<String, Value> = request
                .options
                .iter()
                .map(|option| {
                    let description = if option.description.trim().is_empty() {
                        option.label.clone()
                    } else {
                        option.description.clone()
                    };
                    (option.label.clone(), Value::String(description))
                })
                .collect();
            json!({
                "type": "choice",
                "instructions": instructions,
                "options": options,
                "criteria": criteria,
            })
        }
        DecisionKind::Score => {
            let criteria: Vec<Value> = if request.options.len() >= 2 {
                request
                    .options
                    .iter()
                    .enumerate()
                    .map(|(index, option)| {
                        let score = option.label.parse::<f64>().unwrap_or(index as f64);
                        let text = if option.description.trim().is_empty() {
                            option.label.clone()
                        } else {
                            option.description.clone()
                        };
                        match schema {
                            ScoreWireSchema::Canonical => json!({
                                "score": score,
                                "description": text,
                            }),
                            ScoreWireSchema::ValueLabel => json!({
                                "value": score,
                                "label": text,
                            }),
                        }
                    })
                    .collect()
            } else {
                vec![
                    json!({"score": 0, "description": "irrelevant"}),
                    json!({"score": 50, "description": "partial"}),
                    json!({"score": 100, "description": "relevant"}),
                ]
            };
            json!({
                "type": "score",
                "instructions": instructions,
                "criteria": criteria,
            })
        }
        DecisionKind::Noul => json!({
            "type": "noul",
            "instructions": instructions,
        }),
    }
}

fn decode_group_answers(
    outcome: Result<PostOutcome, DecisionError>,
    group: &[(usize, DecideRequest)],
    elapsed_ms: u64,
    slots: &mut [Option<Result<Decision, DecisionError>>],
) {
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(error) => {
            for (index, _) in group {
                slots[*index] = Some(Err(error.clone()));
            }
            return;
        }
    };
    let body = outcome.body;
    let Some(answers) = body.get("answers").and_then(Value::as_object) else {
        for (index, _) in group {
            slots[*index] = Some(Err(DecisionError::Decode(
                "missing answers object".to_string(),
            )));
        }
        return;
    };
    for (wire_index, (original, request)) in group.iter().enumerate() {
        let answer = answers
            .get(&format!("q{}", wire_index + 1))
            .ok_or_else(|| DecisionError::Decode(format!("missing answers.q{}", wire_index + 1)));
        let outcome = match answer {
            Ok(answer) => decision_from_answer(answer, request, elapsed_ms).map(|mut d| {
                d.request_bytes = Some(outcome.request_bytes);
                d.response_bytes = Some(outcome.response_bytes);
                d
            }),
            Err(error) => Err(error),
        };
        slots[*original] = Some(outcome);
    }
}

fn resolve_declared_rung<'a>(
    declared: &'a [String],
    score_str: &str,
    numeric_score: Option<f64>,
) -> Option<&'a str> {
    if let Some(exact) = declared.iter().find(|rung| rung.as_str() == score_str) {
        return Some(exact.as_str());
    }
    let value = numeric_score?;
    if !value.is_finite() {
        return None;
    }
    let norm = if value == 0.0 { 0.0 } else { value };
    let mut hit: Option<&'a str> = None;
    for rung in declared {
        let Ok(parsed) = rung.parse::<f64>() else {
            continue;
        };
        if !parsed.is_finite() {
            continue;
        }
        let candidate = if parsed == 0.0 { 0.0 } else { parsed };
        if candidate.total_cmp(&norm) == std::cmp::Ordering::Equal {
            if hit.is_some() {
                return None;
            }
            hit = Some(rung.as_str());
        }
    }
    hit
}

/// Map one native answer to the shared `Decision`. Pure.
///
/// Reply identity is validated, never coerced: the answer `type` must
/// match the requested kind (a wrong-kind reply is `Decode`, never a
/// silent reinterpretation); the winning label must name a requested
/// ballot entry (off-ballot is `Decode`); every ballot entry must carry
/// finite measured mass (sparse coverage is `Decode`, never an invented
/// prior); score distributions follow the declared rung order so the
/// ordinal moment runs over the caller's ranking, not the wire order.
/// Insufficient evidence is a typed fault — mass is never invented.
pub fn decision_from_answer(
    answer: &Value,
    request: &DecideRequest,
    latency_ms: u64,
) -> Result<Decision, DecisionError> {
    let kind = answer
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or(request.kind.as_str());
    // Wrong-kind replies never coerce: the endpoint must answer the
    // ballot it was asked.
    if kind != request.kind.as_str() {
        return Err(DecisionError::Decode(format!(
            "wrong answer kind {kind:?} for {:?} ballot",
            request.kind.as_str()
        )));
    }
    let mut decision = match kind {
        "choice" => {
            let label = answer
                .get("choice")
                .and_then(Value::as_str)
                .ok_or_else(|| DecisionError::Decode("choice has no label".to_string()))?;
            let ballot: Vec<String> = request.options.iter().map(|o| o.label.clone()).collect();
            if !ballot.is_empty() && !ballot.iter().any(|b| b == label) {
                return Err(DecisionError::Decode(format!(
                    "choice label {label:?} not on ballot"
                )));
            }
            let distribution = probabilities(answer)?;
            validate_ballot_coverage(&ballot, &distribution)?;
            Decision::from_distribution(
                label,
                distribution,
                request.model.clone(),
                request.version,
                latency_ms,
                false,
            )
        }
        "score" => {
            let winner_num = answer
                .get("score")
                .and_then(Value::as_f64)
                .ok_or_else(|| DecisionError::Decode("score has no value".to_string()))?;
            if !winner_num.is_finite() {
                return Err(DecisionError::Decode("score winner not finite".to_string()));
            }
            let winner_raw = winner_num.to_string();
            let declared: Vec<String> = request.options.iter().map(|o| o.label.clone()).collect();
            let label = if declared.is_empty() {
                winner_raw.clone()
            } else {
                resolve_declared_rung(&declared, &winner_raw, Some(winner_num))
                    .ok_or_else(|| {
                        DecisionError::Decode(format!("score winner {winner_raw:?} not on ballot"))
                    })?
                    .to_string()
            };
            let mut by_label: std::collections::HashMap<String, f64> =
                std::collections::HashMap::new();
            if let Some(probabilities) = answer.get("probabilities").and_then(Value::as_object) {
                let legend = answer.get("legend").and_then(Value::as_object);
                for (key, probability) in probabilities {
                    let Some(probability) = probability.as_f64() else {
                        continue;
                    };
                    if !probability.is_finite() {
                        return Err(DecisionError::Decode(
                            "score probability not finite".to_string(),
                        ));
                    }
                    let legend_num = legend.and_then(|legend| legend.get(key)).and_then(|entry| {
                        entry
                            .get("score")
                            .or_else(|| entry.get("value"))
                            .and_then(Value::as_f64)
                    });
                    let candidate_raw =
                        legend_num.map_or_else(|| key.clone(), |score| score.to_string());
                    let numeric = legend_num.or_else(|| key.parse::<f64>().ok());
                    let label = if declared.is_empty() {
                        candidate_raw
                    } else {
                        match resolve_declared_rung(&declared, &candidate_raw, numeric) {
                            Some(rung) => rung.to_string(),
                            None => candidate_raw,
                        }
                    };
                    by_label.insert(label, probability);
                }
            }
            // Declared rung order, not wire order: the ordinal moment
            // runs over distribution order.
            let mut distribution: Vec<(String, f64)> = Vec::new();
            if declared.is_empty() {
                // No declared ballot (legacy raw path): keep wire masses
                // in sorted key order for determinism, but still require
                // the winner to carry measured mass.
                let mut keys: Vec<String> = by_label.keys().cloned().collect();
                keys.sort();
                for key in keys {
                    if let Some(mass) = by_label.get(&key) {
                        distribution.push((key, *mass));
                    }
                }
            } else {
                for rung in &declared {
                    let Some(mass) = by_label.get(rung) else {
                        return Err(DecisionError::Decode(format!(
                            "score rung {rung:?} has no measured mass"
                        )));
                    };
                    distribution.push((rung.clone(), *mass));
                }
                // Off-ballot masses never become measured answers.
                if by_label.len() != declared.len() {
                    return Err(DecisionError::Decode(
                        "score probabilities do not match declared rungs".to_string(),
                    ));
                }
            }
            if !distribution
                .iter()
                .any(|(candidate, _)| candidate == &label)
            {
                return Err(DecisionError::Decode(format!(
                    "score winner {label:?} has no measured mass"
                )));
            }
            Decision::from_distribution(
                &label,
                distribution,
                request.model.clone(),
                request.version,
                latency_ms,
                false,
            )
        }
        "noul" => {
            let p_no = answer
                .get("noul")
                .and_then(Value::as_f64)
                .ok_or_else(|| DecisionError::Decode("noul has no probability".to_string()))?;
            if !p_no.is_finite() {
                return Err(DecisionError::Decode(
                    "noul probability not finite".to_string(),
                ));
            }
            if !(0.0..=1.0).contains(&p_no) {
                return Err(DecisionError::Decode(
                    "noul probability out of range".to_string(),
                ));
            }
            let label = if p_no >= 0.5 { "No" } else { "Yes" };
            Decision::from_distribution(
                label,
                vec![
                    ("No".to_string(), p_no.clamp(0.0, 1.0)),
                    ("Yes".to_string(), (1.0 - p_no).clamp(0.0, 1.0)),
                ],
                request.model.clone(),
                request.version,
                latency_ms,
                false,
            )
        }
        other => Err(DecisionError::Decode(format!(
            "unknown systemone answer type: {other}"
        ))),
    }?;
    decision.question_id.clone_from(&request.question_id);
    Ok(decision)
}

/// Every ballot entry must carry finite measured mass, and no mass may
/// name an entry off the ballot. Empty ballots (legacy raw path) skip
/// coverage — the wire is the only evidence.
fn validate_ballot_coverage(
    ballot: &[String],
    distribution: &[(String, f64)],
) -> Result<(), DecisionError> {
    if ballot.is_empty() {
        return Ok(());
    }
    for (label, mass) in distribution {
        if !mass.is_finite() {
            return Err(DecisionError::Decode(format!(
                "probability for {label:?} not finite"
            )));
        }
        if !ballot.iter().any(|b| b == label) {
            return Err(DecisionError::Decode(format!(
                "probability names off-ballot label {label:?}"
            )));
        }
    }
    for wanted in ballot {
        if !distribution.iter().any(|(label, _)| label == wanted) {
            return Err(DecisionError::Decode(format!(
                "ballot label {wanted:?} has no measured mass"
            )));
        }
    }
    Ok(())
}

fn probabilities(answer: &Value) -> Result<Vec<(String, f64)>, DecisionError> {
    let object = answer
        .get("probabilities")
        .and_then(Value::as_object)
        .ok_or_else(|| DecisionError::Decode("choice has no probabilities".to_string()))?;
    let distribution: Vec<(String, f64)> = object
        .iter()
        .filter_map(|(label, probability)| {
            probability
                .as_f64()
                .map(|probability| (label.clone(), probability))
        })
        .collect();
    if distribution.is_empty() {
        return Err(DecisionError::Decode(
            "choice probabilities are empty".to_string(),
        ));
    }
    Ok(distribution)
}

#[cfg(test)]
#[path = "../../tests/decision_systemone.rs"]
mod systemone_tests;
