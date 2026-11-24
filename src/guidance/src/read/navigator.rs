//! Navigator: the single home for explain-time judgments.
//!
//! Converts a shared judge backend into a paired decision client
//! once per call, rebuilds each judge family's requests through one
//! constructor (same prompt bytes as the hand-rolled judge, never
//! reworded), and routes scope choices through the shared
//! hierarchical match. Rank demotes, never filters; filtering still
//! needs registry authorization exactly as before.
//!
//! Stage order (no plan type minted — straight-line rank-only code):
//! shortlist → `judge_requests` → `judge_with_client[_cached]` →
//! `demote_by_verdict` → `admit_top` (admit only when authorized).

use fluent_llm::client::LlmClient;
use fluent_llm::decision::{
    CacheKeyInput, DecideRequest, Decision, DecisionError, DecisionKind, FlowAsk,
};

use crate::read::decide::{CandidateLabel, CandidateVerdict};

/// Build a paired decision client for one judge call: model plus
/// backend atomically, so bulk rendering can never read a model the
/// backend was not built for. Endpoint identity comes from the judge
/// (stable per call site) so cache keys never collide across backends.
#[must_use]
pub fn paired_client(judge: &crate::read::engine::JudgeCtx) -> LlmClient {
    LlmClient::deciding(
        &judge.endpoint,
        &judge.model,
        std::sync::Arc::clone(&judge.backend),
    )
}

/// Single request-construction home for one judge family: shared
/// `Query + numbered excerpts` state, per-candidate template and
/// question, family ballot in declared order. Same bytes as the
/// hand-rolled judge, never reworded.
pub fn judge_requests<L: CandidateLabel>(
    query: &str,
    candidates: &[(String, String)],
    model: &str,
    timeout: std::time::Duration,
) -> (Vec<String>, Vec<DecideRequest>) {
    if candidates.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let capped: Vec<(String, String)> = candidates
        .iter()
        .take(crate::read::decide::JUDGE_MAX_FINDINGS)
        .map(|(id, excerpt)| {
            let excerpt = if excerpt.len() > crate::read::decide::JUDGE_MAX_EXCERPT_CHARS {
                common_core::string::truncate_utf8(
                    excerpt,
                    crate::read::decide::JUDGE_MAX_EXCERPT_CHARS,
                )
            } else {
                excerpt.clone()
            };
            (id.clone(), excerpt)
        })
        .collect();
    let mut state = format!("Query: {query}\n");
    for (index, (label, excerpt)) in capped.iter().enumerate() {
        state.push_str(&L::state_line(index, label, excerpt));
    }
    let ids: Vec<String> = capped.iter().map(|(id, _)| id.clone()).collect();
    let requests: Vec<DecideRequest> = capped
        .iter()
        .enumerate()
        .map(|(index, (label, _))| DecideRequest {
            prompt: L::prompt(index),
            state: state.clone(),
            question: L::question(index, label),
            options: L::options(),
            kind: DecisionKind::Choice,
            version: 1,
            timeout,
            model: model.to_string(),
        })
        .collect();
    (ids, requests)
}

/// Map one batch outcome to the family verdict: winner labels parse,
/// transport or decode failures fall back to the family default.
/// Confidence is producer self-doubt (ordering and logs only, never
/// a filter); the unified gate decides consideration downstream.
pub fn verdict_for<L: CandidateLabel>(
    id: String,
    outcome: Result<Decision, DecisionError>,
) -> CandidateVerdict<L> {
    match outcome {
        Ok(decision) => CandidateVerdict {
            id,
            label: L::from_label(&decision.label),
            confidence: decision.confidence,
        },
        Err(_) => CandidateVerdict {
            id,
            label: L::from_label(""),
            confidence: 0.0,
        },
    }
}

/// Cache key for one finding verdict: the shared `CacheKeyInput`
/// framing (spec id/version, model, endpoint, fingerprint) instead of
/// a hand-rolled hash. Single home for the finding-path keys below.
pub(crate) fn finding_cache_key(
    query: &str,
    id: &str,
    excerpt: &str,
    judge: &crate::read::engine::JudgeCtx,
) -> String {
    CacheKeyInput {
        state: format!("{id}|{excerpt}"),
        question: query.to_string(),
        question_id: "finding".to_string(),
        version: crate::read::calibration::FINDING_QUESTION_VERSION,
        model: judge.model.clone(),
        endpoint: judge.endpoint.clone(),
        extras: serde_json::Value::Null,
        think: None,
        fingerprint: judge.fingerprint.clone(),
    }
    .key()
}

/// Judge candidates through a paired client with a fingerprint-scoped
/// cache overlay: same `DecideRequest` bytes as `judge_with_client`
/// (via the single constructor above), hits return `cached=true`
/// without a send, misses fan out and only non-degraded successes
/// populate. Additive: `judge_with_client` stays byte-identical for
/// callers that manage their own cache.
pub async fn judge_with_client_cached<L: CandidateLabel>(
    client: &LlmClient,
    query: &str,
    candidates: &[(String, String)],
    cache: &fluent_llm::decision::DecisionCache,
    fingerprint: Option<String>,
) -> Vec<CandidateVerdict<L>> {
    let (ids, requests) = judge_requests::<L>(
        query,
        candidates,
        &client.decider.model,
        std::time::Duration::from_millis(fluent_llm::timeouts::PerAttemptTimeout::MILLIS),
    );
    if requests.is_empty() {
        return Vec::new();
    }
    let mut slots: Vec<Option<CandidateVerdict<L>>> = Vec::new();
    slots.resize_with(ids.len(), || None);
    let mut miss_order: Vec<usize> = Vec::new();
    let mut miss_requests: Vec<DecideRequest> = Vec::new();
    let mut miss_keys: Vec<String> = Vec::new();
    for (index, (id, request)) in ids.iter().zip(requests.iter()).enumerate() {
        let key = CacheKeyInput {
            state: request.state.clone(),
            question: request.question.clone(),
            question_id: format!("judge:{}", std::any::type_name::<L>()),
            version: request.version,
            model: client.decider.model.clone(),
            endpoint: client.decider.api_base.clone(),
            extras: serde_json::Value::Null,
            think: None,
            fingerprint: fingerprint.clone(),
        }
        .key();
        if let Some(hit) = cache.get(&key) {
            slots[index] = Some(CandidateVerdict {
                id: id.clone(),
                label: L::from_label(&hit.label),
                confidence: hit.confidence,
            });
        } else {
            miss_order.push(index);
            miss_requests.push(request.clone());
            miss_keys.push(key);
        }
    }
    if !miss_requests.is_empty() {
        let outcomes = client.decide_batch_requests(miss_requests, None).await;
        for ((slot, key), outcome) in miss_order.into_iter().zip(miss_keys).zip(outcomes) {
            let (slot, key) = (slot, key);
            match outcome {
                Ok(decision) => {
                    if !decision.degraded {
                        cache.insert(key, decision.clone());
                    }
                    slots[slot] = Some(verdict_for(ids[slot].clone(), Ok(decision)));
                }
                Err(error) => {
                    slots[slot] = Some(verdict_for(ids[slot].clone(), Err(error)));
                }
            }
        }
    }
    slots
        .into_iter()
        .map(|slot| slot.expect("every index filled: hits, misses, or fail-closed verdicts"))
        .collect()
}

/// Judge candidates through a paired client: same requests as the
/// hand-rolled judge (via the single constructor above), same
/// fail-closed mapping, but model pairing cannot drift and the batch
/// path is the shared bulk fan-out.
pub async fn judge_with_client<L: CandidateLabel>(
    client: &LlmClient,
    query: &str,
    candidates: &[(String, String)],
) -> Vec<CandidateVerdict<L>> {
    let (ids, requests) = judge_requests::<L>(
        query,
        candidates,
        &client.decider.model,
        std::time::Duration::from_millis(fluent_llm::timeouts::PerAttemptTimeout::MILLIS),
    );
    if requests.is_empty() {
        return Vec::new();
    }
    let outcomes = client.decide_batch_requests(requests, None).await;
    ids.into_iter()
        .zip(outcomes)
        .map(|(id, outcome)| verdict_for(id, outcome))
        .collect()
}

/// Scope choice over a crate shortlist through the shared
/// scope spec: same prompt bytes as the hand-built ladder block,
/// same shortlist ballot, but model pairing cannot drift and the
/// winner clears the unified gate. Below-gate, unknown-label, or
/// transport failure resolves `None` (fallback to funnel terms,
/// labelled). Rank-only: the caller sorts, never filters. Misses fan
/// out through the cached bulk path with the caller fingerprint; an
/// ephemeral breaker guards the send boundary (fail-closed).
pub async fn scope_via_match(
    client: &LlmClient,
    query: &str,
    funnel_terms: &[String],
    crates: &[String],
    fingerprint: Option<String>,
) -> Option<String> {
    use fluent_llm::decision::{decide_all_cached, Question};
    if crates.len() < 2 {
        return None;
    }
    let breaker = fluent_llm::decision::DecisionBreaker::new(3, 60_000).ok()?;
    breaker.check().ok()?;
    // Over-cap ballots tournament through the shared hierarchical
    // core instead of truncating: same scope point, version, question,
    // and thresholds (the tournament chunks the ballot itself), same
    // gate and shadow below. Small ballots keep the cached single
    // question byte-identical.
    if crates.len() > fluent_llm::decision::MAX_DECISION_OPTIONS {
        return scope_via_tournament(client, query, funnel_terms, crates).await;
    }
    let shortlist: Vec<String> = crates.iter().take(10).cloned().collect();
    let spec = crate::query::decision_points::scope_spec(&shortlist);
    let state = crate::query::decision_points::scope_state(query, funnel_terms, &shortlist);
    let questions = [Question {
        spec: &spec,
        state: &state,
        question: query,
    }];
    let cache = crate::read::engine::finding_cache();
    let mut outcomes = decide_all_cached(client, &questions, cache, fingerprint, 1, 2, None).await;
    let outcome = outcomes.pop()?;
    match outcome {
        Ok(decision)
            if fluent_llm::decision::confidence_act(&decision, spec.act_threshold)
                && shortlist.contains(&decision.label) =>
        {
            let _ = crate::query::shadow::scope_shadow(Some(&decision), funnel_terms);
            Some(decision.label)
        }
        _ => None,
    }
}

/// Over-cap scope ballot through the shared hierarchical tournament:
/// same scope point identity (the tournament chunks the ballot
/// itself), same gate and shadow as the single question, same
/// fail-closed `None`. No cache on the tournament path (chunk ballots
/// vary per query); no second chunking rule anywhere.
async fn scope_via_tournament(
    client: &LlmClient,
    query: &str,
    funnel_terms: &[String],
    crates: &[String],
) -> Option<String> {
    let mut ballot: Vec<String> = crates.to_vec();
    ballot.sort();
    ballot.dedup();
    let spec = crate::query::decision_points::scope_spec_full(&ballot);
    let state = crate::query::decision_points::scope_state(query, funnel_terms, &ballot);
    match fluent_llm::decision::route_hierarchical(client, &spec, &state, query, None).await {
        Ok(decision)
            if fluent_llm::decision::confidence_act(&decision, spec.act_threshold)
                && ballot.contains(&decision.label) =>
        {
            let _ = crate::query::shadow::scope_shadow(Some(&decision), funnel_terms);
            Some(decision.label)
        }
        _ => None,
    }
}

/// Pack-aware ask for navigator calls: caller's timeout plus an
/// optional workflow pack, keeping the caller's identity so
/// calibration points stay under the navigator's id.
#[must_use]
pub fn navigator_ask(
    act: f64,
    timeout: std::time::Duration,
    pack: Option<fluent_llm::decision::PromptPack>,
) -> FlowAsk {
    let mut ask = FlowAsk {
        id: "navigator".to_string(),
        version: 1,
        act,
        timeout_ms: timeout.as_millis() as u64,
        pack: None,
    };
    if let Some(pack) = pack {
        ask = ask.with_pack(pack);
    }
    ask
}

#[cfg(test)]
#[path = "../../tests/navigator.rs"]
mod navigator_tests;

#[cfg(test)]
#[path = "../../tests/navigator_calibration.rs"]
mod navigator_calibration_tests;
