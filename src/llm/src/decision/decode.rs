//! Single-token logprobs decoder + text fallback.
//!
//! The endpoint silently ignores grammar/logit constraints, so decoding is
//! prompt-constrain + decode-validate: sum tokenizer variants (leading-space,
//! case) into canonical labels from `content` logprobs only.
//! `reasoning_content` is never an answer.

use crate::decision::types::{Decision, DecisionError};

/// Canonical token form: leading whitespace is a tokenizer artifact.
fn canonical(token: &str) -> &str {
    token.trim_start()
}

/// Single closed-enum matcher core: exact match first, then ASCII
/// case-insensitive match, over an already-normalized `text`.
/// Returns the matched candidate; `None` when nothing matches.
fn match_core<'a>(text: &str, candidates: &[&'a str]) -> Option<&'a str> {
    if let Some(hit) = candidates.iter().copied().find(|c| *c == text) {
        return Some(hit);
    }
    candidates
        .iter()
        .copied()
        .find(|c| c.eq_ignore_ascii_case(text))
}

/// Map a raw token to an expected label: [`match_core`] over the
/// tokenizer-canonical form (leading space stripped). `None` when the
/// token names no candidate.
fn match_label<'a>(token: &str, candidates: &[&'a str]) -> Option<&'a str> {
    match_core(canonical(token), candidates)
}

/// Closed-enum text match for model answers, over the trimmed text —
/// same `match_core` contract as the token matcher, differing only in
/// normalization (both ends trimmed for text, leading-only for
/// tokenizer artifacts). Returns the matched candidate; `None` when
/// nothing matches (callers keep their own fail-closed default). Single
/// home for the `from_label`/`parse_triage_verdict` shape.
#[must_use]
pub fn match_text_label<'a>(text: &str, candidates: &[&'a str]) -> Option<&'a str> {
    match_core(text.trim(), candidates)
}

/// One top-logprob entry: `(token, probability)`.
fn entry_prob(entry: &serde_json::Value) -> Option<(&str, f64)> {
    let token = entry.get("token")?.as_str()?;
    let logprob = entry.get("logprob")?.as_f64()?;
    if !logprob.is_finite() {
        return None;
    }
    Some((token, logprob.exp()))
}

/// Mass on valid labels over the top-logprob entries (`None` when no
/// usable entry exists): the JEV `allowed_token_mass` diagnostic. Low
/// mass with high confidence means the winner was picked from a thin
/// slice of the distribution — prompt drift or head mismatch — and the
/// call site should distrust the concentration numbers.
#[must_use]
pub fn allowed_token_mass(top_logprobs: &[serde_json::Value], candidates: &[&str]) -> Option<f64> {
    if top_logprobs.is_empty() || candidates.is_empty() {
        return None;
    }
    let mut mass = 0.0;
    let mut usable = false;
    for entry in top_logprobs {
        let Some((token, p)) = entry_prob(entry) else {
            continue;
        };
        if !p.is_finite() || p < 0.0 {
            continue;
        }
        usable = true;
        if match_label(token, candidates).is_some() {
            mass += p;
        }
    }
    usable.then_some(mass)
}

/// Opt-in partial-coverage logprob policy: when `min_allowed_token_mass`
/// is `None` (the `strict` default), every ballot candidate must appear in
/// the top logprobs or decoding falls back to text. `Some(floor)` admits a
/// non-degraded decision from partial coverage only when the ballot-token
/// mass in the top entries reaches `floor` **and** the seen winner is
/// provably top-1 (its raw mass exceeds the unseen residual
/// `1.0 - total_top_logprob_mass`, so no missing candidate can outrank
/// it). Unseen candidates carry `0.0` mass. Anything weaker falls back to
/// text (`degraded = true`, never cached). Floors are producer-confidence
/// heuristics: admitting one requires a calibrated task-value sweep plus
/// a must-not-fire control group, never assertion.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DecodePolicy {
    /// Minimum ballot-token mass for partial admission (`None` = strict).
    pub min_allowed_token_mass: Option<f64>,
}

impl DecodePolicy {
    /// Strict default: all candidates must appear in the top logprobs.
    #[must_use]
    pub fn strict() -> Self {
        Self {
            min_allowed_token_mass: None,
        }
    }

    /// Partial-coverage admission at `floor`. The floor earns trust only
    /// through a calibrated control-group sweep.
    #[must_use]
    pub fn with_allowed_token_mass(floor: f64) -> Self {
        Self {
            min_allowed_token_mass: Some(floor),
        }
    }
}

impl Default for DecodePolicy {
    fn default() -> Self {
        Self::strict()
    }
}

/// Extract `(content, reasoning_content, top_logprobs)` from a chat response.
fn parts(response: &serde_json::Value) -> (String, String, Vec<serde_json::Value>) {
    let choice = response
        .get("choices")
        .and_then(|c| c.as_array())
        .and_then(|a| a.first())
        .cloned()
        .unwrap_or_default();
    let content = choice
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
        .unwrap_or("")
        .to_string();
    let reasoning = choice
        .get("message")
        .and_then(|m| m.get("reasoning_content"))
        .and_then(|c| c.as_str())
        .unwrap_or("")
        .to_string();
    let tops = choice
        .get("logprobs")
        .and_then(|l| l.get("content"))
        .and_then(|c| c.as_array())
        .and_then(|a| a.first())
        .and_then(|e| e.get("top_logprobs"))
        .and_then(|t| t.as_array())
        .cloned()
        .unwrap_or_default();
    (content, reasoning, tops)
}

/// Decode with summed variant masses normalized over the expected labels.
/// Strict admission needs every candidate in the top entries; partial
/// admission (explicit policy) additionally proves the seen winner cannot
/// be outranked by unseen mass.
fn from_tops_with_policy(
    tops: &[serde_json::Value],
    candidates: &[&str],
    model: &str,
    version: u64,
    policy: DecodePolicy,
) -> Option<Decision> {
    if tops.is_empty() || candidates.is_empty() {
        return None;
    }
    let mut masses = vec![0.0f64; candidates.len()];
    let mut seen = vec![false; candidates.len()];
    for entry in tops {
        // One corrupt entry (NaN, missing fields) is skipped; the rest
        // still decode. Aborting the whole distribution on one bad row
        // would downgrade every partially-malformed response.
        let Some((token, p)) = entry_prob(entry) else {
            continue;
        };
        if let Some(label) = match_label(token, candidates) {
            let i = candidates.iter().position(|c| *c == label)?;
            masses[i] += p;
            seen[i] = true;
        }
    }
    // Every expected label must appear among the top entries; otherwise the
    // single token cannot discriminate and the caller falls back to text.
    // Partial coverage admits only under an explicit calibrated floor plus
    // a provable-top-1 residual check.
    if seen.iter().any(|s| !s) {
        let floor = policy.min_allowed_token_mass?;
        if !floor.is_finite() || floor <= 0.0 || floor > 1.0 {
            return None;
        }
        if !seen.iter().any(|s| *s) {
            return None;
        }
        let ballot_mass: f64 = masses.iter().sum();
        if !ballot_mass.is_finite() || ballot_mass < floor {
            return None;
        }
        let total_top: f64 = tops
            .iter()
            .filter_map(|entry| entry_prob(entry).map(|(_, p)| p))
            .sum();
        if !total_top.is_finite() {
            return None;
        }
        let residual = (1.0 - total_top).max(0.0);
        let winner_raw = masses.iter().copied().fold(0.0f64, f64::max);
        if winner_raw <= residual || !winner_raw.is_finite() {
            return None;
        }
    }
    let total: f64 = masses.iter().sum();
    if !total.is_finite() || total <= 0.0 {
        return None;
    }
    let distribution: Vec<(String, f64)> = candidates
        .iter()
        .zip(masses.iter())
        .map(|(c, m)| (c.to_string(), m / total))
        .collect();
    let mut order: Vec<usize> = (0..candidates.len()).collect();
    order.sort_by(|a, b| masses[*b].total_cmp(&masses[*a]));
    let label = candidates[order[0]].to_string();
    Decision::from_distribution(&label, distribution, model.to_string(), version, 0, false).ok()
}

#[derive(Default, fluent_wvr::FieldAccess, fluent_wvr::Describable)]
struct LabelDoc {
    #[field(desc = "Decoded single-token label")]
    label: String,
}

/// Text fallback for JSON-wrapped or bare answers, via the shared tolerant
/// codec (`parse_typed`, then `decode_boundary_typed`). Confidence is
/// downgraded: text agreement is weaker than a logprobs majority.
fn fallback(
    content: &str,
    candidates: &[&str],
    model: &str,
    version: u64,
) -> Result<Decision, DecisionError> {
    let stripped = crate::thinking::strip_think_block(content);
    let text = stripped.trim();
    if text.is_empty() {
        return Err(DecisionError::Decode("empty content".to_string()));
    }
    if let Some(label) = match_label(text, candidates) {
        return downgraded(label, candidates, model, version);
    }
    if let Ok(value) =
        crate::parse::parse_typed::<serde_json::Value>(text, &serde_json::Value::Null, |_| {})
    {
        let hits: Vec<&str> = match &value {
            serde_json::Value::String(s) => vec![s.as_str()],
            serde_json::Value::Object(o) => o.values().filter_map(|v| v.as_str()).collect(),
            serde_json::Value::Array(a) => a.iter().filter_map(|v| v.as_str()).collect(),
            _ => vec![],
        };
        for h in hits {
            if let Some(label) = match_label(h.trim(), candidates) {
                return downgraded(label, candidates, model, version);
            }
        }
    }
    if let Ok((doc, _)) = fluent_wvr::decode_boundary_typed::<LabelDoc>(text)
        && let Some(label) = match_label(doc.label.trim(), candidates)
    {
        return downgraded(label, candidates, model, version);
    }
    Err(DecisionError::Decode(format!(
        "text fallback matched no candidate in {text:?}"
    )))
}

/// Downgraded decision: the label holds 0.5, the rest splits evenly.
/// Marked degraded: an uncalibrated prior, never a measured majority.
/// A single candidate holds 1.0 so the mass stays normalized.
fn downgraded(
    label: &str,
    candidates: &[&str],
    model: &str,
    version: u64,
) -> Result<Decision, DecisionError> {
    let distribution: Vec<(String, f64)> = if candidates.len() <= 1 {
        vec![(label.to_string(), 1.0)]
    } else {
        let rest = 0.5 / (candidates.len() - 1) as f64;
        candidates
            .iter()
            .map(|c| {
                if *c == label {
                    (c.to_string(), 0.5)
                } else {
                    (c.to_string(), rest)
                }
            })
            .collect()
    };
    let mut decision =
        Decision::from_distribution(label, distribution, model.to_string(), version, 0, false)?;
    decision.degraded = true;
    Ok(decision)
}

/// Decode a Choice response over `candidates`.
///
/// ```rust
/// use fluent_llm::decision::decode_choice;
///
/// let body = serde_json::json!({
///     "choices": [{
///         "message": {"role": "assistant", "content": "B"},
///         "logprobs": {"content": [{
///             "token": "B", "logprob": -0.02,
///             "top_logprobs": [
///                 {"token": "B", "logprob": -0.02},
///                 {"token": "A", "logprob": -4.0},
///             ],
///         }]},
///     }],
/// });
/// assert_eq!(decode_choice(&body, &["A", "B"], "m", 1).expect("decode").label, "B");
/// ```
pub fn decode_choice(
    response: &serde_json::Value,
    candidates: &[&str],
    model: &str,
    question_version: u64,
) -> Result<Decision, DecisionError> {
    decode_with_policy(
        response,
        candidates,
        model,
        question_version,
        DecodePolicy::strict(),
    )
}

/// Decode a Choice response under an explicit partial-coverage policy.
/// `strict()` behaves exactly like [`decode_choice`]; a calibrated floor
/// admits strong partial majorities without text-fallback degradation.
pub fn decode_choice_with_policy(
    response: &serde_json::Value,
    candidates: &[&str],
    model: &str,
    question_version: u64,
    policy: DecodePolicy,
) -> Result<Decision, DecisionError> {
    decode_with_policy(response, candidates, model, question_version, policy)
}

/// Decode an ordinal Score response over ordered `rungs` (rank order =
/// distribution order). Shares the variant-sum core with Choice; rank
/// semantics come from `score_moment`, not the label.
///
/// ```rust
/// use fluent_llm::decision::{decode_score, score_moment};
///
/// let body = serde_json::json!({
///     "choices": [{
///         "message": {"role": "assistant", "content": "5"},
///         "logprobs": {"content": [{
///             "token": "5", "logprob": -0.02,
///             "top_logprobs": [
///                 {"token": "5", "logprob": -0.02},
///                 {"token": "4", "logprob": -4.0},
///             ],
///         }]},
///     }],
/// });
/// let d = decode_score(&body, &["4", "5"], "m", 1).expect("score");
/// assert!(score_moment(&d).expect("moment").expected > 0.5);
/// ```
pub fn decode_score(
    response: &serde_json::Value,
    rungs: &[&str],
    model: &str,
    question_version: u64,
) -> Result<Decision, DecisionError> {
    if rungs.len() < 2 {
        return Err(DecisionError::Decode(
            "score needs at least two rungs".to_string(),
        ));
    }
    decode_with_policy(
        response,
        rungs,
        model,
        question_version,
        DecodePolicy::strict(),
    )
}

/// Decode a Score response under an explicit partial-coverage policy.
/// `strict()` behaves exactly like [`decode_score`].
pub fn decode_score_with_policy(
    response: &serde_json::Value,
    rungs: &[&str],
    model: &str,
    question_version: u64,
    policy: DecodePolicy,
) -> Result<Decision, DecisionError> {
    if rungs.len() < 2 {
        return Err(DecisionError::Decode(
            "score needs at least two rungs".to_string(),
        ));
    }
    decode_with_policy(response, rungs, model, question_version, policy)
}

/// Decode a yes/no response.
///
/// ```rust
/// use fluent_llm::decision::decode_noul;
///
/// let body = serde_json::json!({
///     "choices": [{"message": {"role": "assistant", "content": "Yes"}}],
/// });
/// assert_eq!(decode_noul(&body, "m", 1).expect("fallback").label, "Yes");
/// ```
pub fn decode_noul(
    response: &serde_json::Value,
    model: &str,
    question_version: u64,
) -> Result<Decision, DecisionError> {
    decode(response, &["Yes", "No"], model, question_version)
}

fn decode(
    response: &serde_json::Value,
    candidates: &[&str],
    model: &str,
    question_version: u64,
) -> Result<Decision, DecisionError> {
    decode_with_policy(
        response,
        candidates,
        model,
        question_version,
        DecodePolicy::strict(),
    )
}

fn decode_with_policy(
    response: &serde_json::Value,
    candidates: &[&str],
    model: &str,
    question_version: u64,
    policy: DecodePolicy,
) -> Result<Decision, DecisionError> {
    let (content, reasoning, tops) = parts(response);
    // Reasoning hijack: the single token went to `reasoning_content`, so the
    // content logprobs cannot discriminate — straight to text fallback (which
    // refuses the empty content with `Decode`, never a label).
    if content.trim().is_empty() && !reasoning.trim().is_empty() {
        return fallback(&content, candidates, model, question_version);
    }
    if let Some(d) = from_tops_with_policy(&tops, candidates, model, question_version, policy) {
        return Ok(d);
    }
    fallback(&content, candidates, model, question_version)
}
