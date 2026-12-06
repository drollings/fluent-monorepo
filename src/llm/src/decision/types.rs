//! Decision types + pure policy (no I/O).
//!
//! Producer confidence (`confidence` = top-1 probability, `margin` = top-1
//! minus top-2) measures the model's self-doubt, never task-value
//! correctness. Thresholds are per decision point and calibrated before
//! they gate or cache anything.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Which bounded shape a decision takes.
///
/// ```rust
/// use fluent_llm::decision::DecisionKind;
///
/// assert_eq!(DecisionKind::Choice.as_str(), "choice");
/// assert_eq!(
///     DecisionKind::parse("noul"),
///     Ok(DecisionKind::Noul)
/// );
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DecisionKind {
    Choice,
    Score,
    Noul,
}

impl DecisionKind {
    /// Canonical spelling for config and field access.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Choice => "choice",
            Self::Score => "score",
            Self::Noul => "noul",
        }
    }

    /// Parse a canonical spelling; garbage names all three spellings.
    pub fn parse(raw: &str) -> Result<Self, UnknownDecisionKind> {
        match raw.trim().to_lowercase().as_str() {
            "choice" => Ok(Self::Choice),
            "score" => Ok(Self::Score),
            "noul" => Ok(Self::Noul),
            _ => Err(UnknownDecisionKind(raw.to_string())),
        }
    }
}

/// Rejected decision-kind spelling.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("unknown decision kind: {0:?} (expected choice|score|noul)")]
pub struct UnknownDecisionKind(pub String);

/// One bounded judgment with its full distribution.
///
/// `confidence` (top-1 mass) and `certainty` (normalized inverse entropy,
/// the JEV dual readout: decider clients read `confidence`, reflex clients
/// read `certainty`) measure *concentration*, never correctness — a peaked
/// distribution over wrong options is still wrong. See the crate-level
/// calibration story before gating anything on either number.
///
/// ```rust
/// use fluent_llm::decision::Decision;
///
/// let d = Decision::from_distribution(
///     "B",
///     vec![("B".to_string(), 0.8), ("A".to_string(), 0.2)],
///     "model".to_string(),
///     1,
///     0,
///     false,
/// )
/// .expect("distribution");
/// assert!((d.confidence - 0.8).abs() < 1e-9);
/// assert!((d.margin - 0.6).abs() < 1e-9);
/// assert!((0.0..=1.0).contains(&d.certainty));
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    pub label: String,
    pub distribution: Vec<(String, f64)>,
    /// Producer confidence: top-1 probability (self-doubt, not correctness).
    pub confidence: f64,
    /// Top-1 minus top-2 probability gap.
    pub margin: f64,
    /// Normalized inverse entropy over the distribution
    /// (`1 - H(p)/ln(K)`, clamped to `[0, 1]`; `1.0` for a single
    /// option): concentration measured the reflex way, so dual-readout
    /// consumers never recompute it from the distribution.
    /// Old records without this field load as `0.0` (fully uncertain —
    /// the fail-closed direction for any gate that reads it).
    #[serde(default)]
    pub certainty: f64,
    /// True when the distribution is an uncalibrated text-fallback prior
    /// rather than a measured logprobs majority: capped below `Act` and
    /// never cached as a calibrated result.
    #[serde(default)]
    pub degraded: bool,
    pub model: String,
    pub question_version: u64,
    /// Decision-point identity carried from the request. Empty means the
    /// producer supplied no point, so task-value gates fail closed.
    #[serde(default)]
    pub question_id: String,
    pub latency_ms: u64,
    pub cached: bool,
    /// Wire bytes sent for the call that produced this decision, when the
    /// producing transport measured them. Lets sync callers read sizes off
    /// the decision instead of scraping audit sinks.
    #[serde(default)]
    pub request_bytes: Option<usize>,
    /// Wire bytes received for the call that produced this decision.
    #[serde(default)]
    pub response_bytes: Option<usize>,
}

impl Decision {
    /// Build from a label plus its probability distribution.
    ///
    /// Rejects empty, label-absent, non-finite, negative, and all-zero
    /// inputs with `Decode`. Stored weights are normalized to sum to
    /// `1.0`, so unnormalized positive masses and `f32` rounding drift
    /// cannot skew `confidence` or `certainty`. The returned decision
    /// starts with an empty `question_id`; attach the point with
    /// [`with_question_id`](Self::with_question_id).
    pub fn from_distribution(
        label: &str,
        distribution: Vec<(String, f64)>,
        model: String,
        question_version: u64,
        latency_ms: u64,
        cached: bool,
    ) -> Result<Self, DecisionError> {
        if distribution.is_empty() {
            return Err(DecisionError::Decode("empty distribution".to_string()));
        }
        if !distribution.iter().any(|(l, _)| l == label) {
            return Err(DecisionError::Decode(format!(
                "label {label:?} not in distribution"
            )));
        }
        if distribution.iter().any(|(_, p)| !p.is_finite() || *p < 0.0) {
            return Err(DecisionError::Decode(
                "distribution has non-finite or negative mass".to_string(),
            ));
        }
        let total: f64 = distribution.iter().map(|(_, p)| *p).sum();
        if !total.is_finite() || total <= 0.0 {
            return Err(DecisionError::Decode(format!(
                "distribution mass {total} not positive"
            )));
        }
        let distribution: Vec<(String, f64)> = distribution
            .into_iter()
            .map(|(label, p)| (label, p / total))
            .collect();
        let mut sorted = distribution.clone();
        sorted.sort_by(|a, b| b.1.total_cmp(&a.1));
        let top = sorted[0].1;
        let second = sorted.get(1).map_or(0.0, |(_, p)| *p);
        Ok(Self {
            label: label.to_string(),
            distribution,
            request_bytes: None,
            response_bytes: None,
            confidence: top,
            margin: (top - second).max(0.0),
            certainty: normalized_inverse_entropy(
                &sorted.iter().map(|(_, p)| *p).collect::<Vec<_>>(),
            ),
            degraded: false,
            model,
            question_version,
            question_id: String::new(),
            latency_ms,
            cached,
        })
    }

    /// Attach the decision-point identity carried by the request.
    #[must_use]
    pub fn with_question_id(mut self, question_id: impl Into<String>) -> Self {
        self.question_id = question_id.into();
        self
    }

    /// Recompute `certainty` from the stored distribution. Old records
    /// deserialized without `certainty` load as `0.0` (fail-closed); call
    /// this after load to restore the deterministic value instead of
    /// averaging stale zeros into fresh stats. Backfills only when the
    /// stored value is stale beyond rounding noise, so genuine zeros
    /// (uniform distributions) are left untouched.
    #[must_use]
    pub fn with_certainty_backfilled(mut self) -> Self {
        if self.is_certainty_stale() {
            let mut sorted: Vec<f64> = self.distribution.iter().map(|(_, p)| *p).collect();
            sorted.sort_by(|a, b| b.total_cmp(a));
            self.certainty = normalized_inverse_entropy(&sorted);
        }
        self
    }

    /// True when the stored `certainty` differs from the deterministic
    /// recomputation beyond rounding noise (missing or drifted value).
    /// Genuine uniform zeros compare equal and are not stale. Empty
    /// distributions never backfill: unmeasurable stays `0.0` fail-closed
    /// rather than claiming full concentration.
    #[must_use]
    pub fn is_certainty_stale(&self) -> bool {
        if self.distribution.is_empty() {
            return false;
        }
        let mut sorted: Vec<f64> = self.distribution.iter().map(|(_, p)| *p).collect();
        sorted.sort_by(|a, b| b.total_cmp(a));
        let computed = normalized_inverse_entropy(&sorted);
        (computed - self.certainty).abs() > 1e-12
    }
}

/// [`normalized_inverse_entropy`]: normalized inverse entropy (`1 - H(p)/ln(K)`,
/// clamped to `[0, 1]`) over a probability slice: `1.0` is fully peaked,
/// `0.0` is uniform.
/// Order-independent. Empty is unmeasurable (`0.0` fail-closed); a single
/// option is fully concentrated (`1.0`).
#[must_use]
pub fn normalized_inverse_entropy(probs: &[f64]) -> f64 {
    if probs.is_empty() {
        return 0.0;
    }
    debug_assert!(
        probs.iter().all(|p| p.is_finite() && *p >= 0.0),
        "normalized_inverse_entropy expects finite non-negative probabilities"
    );
    if probs.len() <= 1 {
        return 1.0;
    }
    let entropy: f64 = probs
        .iter()
        .filter(|p| **p > 0.0)
        .map(|p| -p * p.ln())
        .sum();
    let max = (probs.len() as f64).ln();
    if !max.is_finite() || max <= 0.0 {
        return 1.0;
    }
    (1.0 - entropy / max).clamp(0.0, 1.0)
}

/// How a decision attempt failed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DecisionError {
    /// Transport failure (timeout, refused, 5xx): task-value transient —
    /// the only variant the ladder may retry past.
    #[error("decision unavailable: {0}")]
    Unavailable(String),
    /// Permanent rejection (4xx, bad request): never retried, never cached.
    #[error("decision rejected: {0}")]
    Rejected(String),
    /// The response could not be decoded into a label.
    #[error("decision decode failed: {0}")]
    Decode(String),
}

impl DecisionError {
    #[must_use]
    pub fn is_unavailable(&self) -> bool {
        matches!(self, Self::Unavailable(_))
    }

    #[must_use]
    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::Unavailable(_))
    }
}

impl common_core::retry::Retryable for DecisionError {
    fn is_retryable(&self) -> bool {
        DecisionError::is_retryable(self)
    }
}

impl From<crate::protocol::LlmError> for DecisionError {
    fn from(e: crate::protocol::LlmError) -> Self {
        if e.is_retryable() {
            Self::Unavailable(e.to_string())
        } else {
            Self::Rejected(e.to_string())
        }
    }
}

/// Per-decision-point thresholds mapping confidence to a verdict.
///
/// `act`/`review` are producer-confidence gates; they earn task-value trust
/// only through calibration on labeled cases plus a must-not-fire control
/// group — never by assertion.
///
/// ```rust
/// use fluent_llm::decision::ThresholdSet;
///
/// assert!(ThresholdSet { act: 0.9, review: 0.7 }.validate().is_ok());
/// assert!(ThresholdSet { act: 0.5, review: 0.8 }.validate().is_err());
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ThresholdSet {
    /// Act threshold: confidence-gated (producer self-doubt), never a
    /// correctness verdict on its own.
    pub act: f64,
    /// Review threshold: confidence-gated, like `act`.
    pub review: f64,
}

/// A rejected threshold set: bounds or ordering violated.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum ThresholdError {
    #[error("threshold {name} out of range [0,1]: {value}")]
    OutOfRange { name: &'static str, value: f64 },
    #[error("act ({act}) must be >= review ({review})")]
    BadOrder { act: f64, review: f64 },
}

impl ThresholdSet {
    /// Checked constructor: bounds `[0,1]` and `act >= review`.
    pub fn new(act: f64, review: f64) -> Result<Self, ThresholdError> {
        let set = Self { act, review };
        set.validate().map(|()| set)
    }

    /// Check bounds (`[0,1]`) and ordering (`act >= review`).
    pub fn validate(&self) -> Result<(), ThresholdError> {
        for (name, v) in [("act", self.act), ("review", self.review)] {
            if !(0.0..=1.0).contains(&v) {
                return Err(ThresholdError::OutOfRange { name, value: v });
            }
        }
        if self.act < self.review {
            return Err(ThresholdError::BadOrder {
                act: self.act,
                review: self.review,
            });
        }
        Ok(())
    }
}

/// Task-value verdict for one decision at its own thresholds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Verdict {
    Act,
    Review,
    Escalate,
}

/// Map a decision plus its own thresholds to a verdict (pure).
///
/// ```rust
/// use fluent_llm::decision::{decide_verdict, Decision, ThresholdSet, Verdict};
///
/// let d = Decision::from_distribution(
///     "B",
///     vec![("B".to_string(), 0.95), ("A".to_string(), 0.05)],
///     "m".to_string(),
///     1,
///     0,
///     false,
/// )
/// .expect("decision");
/// let t = ThresholdSet { act: 0.9, review: 0.7 };
/// assert_eq!(decide_verdict(&d, &t), Verdict::Act);
/// ```
///
/// A degraded decision (uncalibrated text-fallback prior) is capped below
/// `Act`: it can ask for review, never act on invented confidence.
#[must_use]
pub fn decide_verdict(decision: &Decision, thresholds: &ThresholdSet) -> Verdict {
    if thresholds.validate().is_err() || !decision.confidence.is_finite() {
        return Verdict::Escalate;
    }
    let verdict = if decision.confidence >= thresholds.act {
        Verdict::Act
    } else if decision.confidence >= thresholds.review {
        Verdict::Review
    } else {
        Verdict::Escalate
    };
    if decision.degraded && verdict == Verdict::Act {
        Verdict::Review
    } else {
        verdict
    }
}

/// Single gated-consideration core: producer self-doubt plus the
/// uncalibrated-prior flag. Confidence says how peaked the output was;
/// `degraded` says the mass is invented. Task-value trust comes only
/// from calibration, never from this number alone.
#[must_use]
pub fn confidence_act(decision: &Decision, act: f64) -> bool {
    !decision.degraded && decision.confidence >= act
}

/// P(yes) mass of a Noul decision: the normalized weight on the `Yes` label.
/// `None` when the distribution names no `Yes` label.
///
/// ```rust
/// use fluent_llm::decision::{noul_p_yes, Decision};
///
/// let d = Decision::from_distribution(
///     "No",
///     vec![("Yes".to_string(), 0.05), ("No".to_string(), 0.95)],
///     "m".to_string(),
///     1,
///     0,
///     false,
/// )
/// .expect("decision");
/// assert!((noul_p_yes(&d).expect("mass") - 0.05).abs() < 1e-9);
/// ```
#[must_use]
pub fn noul_p_yes(decision: &Decision) -> Option<f64> {
    let total: f64 = decision.distribution.iter().map(|(_, p)| p).sum();
    if !total.is_finite() || total <= 0.0 {
        return None;
    }
    decision
        .distribution
        .iter()
        .find(|(label, _)| label == "Yes")
        .and_then(|(_, p)| {
            if !p.is_finite() {
                return None;
            }
            Some((p / total).clamp(0.0, 1.0))
        })
}

/// Ordinal moment of a Score distribution in rung-index units (`ScoreMoment`).
///
/// ```rust
/// use fluent_llm::decision::{score_moment, Decision};
///
/// let d = Decision::from_distribution(
///     "4",
///     vec![("3".to_string(), 0.2), ("4".to_string(), 0.8)],
///     "m".to_string(),
///     1,
///     0,
///     false,
/// )
/// .expect("decision");
/// let moment = score_moment(&d).expect("moment");
/// assert!((moment.expected - 0.8).abs() < 1e-9);
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScoreMoment {
    /// Expected rung index (0-based over distribution order).
    pub expected: f64,
    /// Standard deviation around it; wide spreads deserve review.
    pub std: f64,
}

/// Expected value and spread over distribution order. `None` on an empty
/// or non-positive distribution. Adjacent-rung errors move the mean
/// slightly; distant ones move it far — the ordinal weighting.
#[must_use]
pub fn score_moment(decision: &Decision) -> Option<ScoreMoment> {
    if decision.distribution.is_empty() {
        return None;
    }
    let total: f64 = decision.distribution.iter().map(|(_, p)| p).sum();
    if !total.is_finite() || total <= 0.0 {
        return None;
    }
    let expected: f64 = decision
        .distribution
        .iter()
        .enumerate()
        .map(|(i, (_, p))| i as f64 * p / total)
        .sum();
    if !expected.is_finite() {
        return None;
    }
    let variance: f64 = decision
        .distribution
        .iter()
        .enumerate()
        .map(|(i, (_, p))| {
            let gap = i as f64 - expected;
            gap * gap * p / total
        })
        .sum();
    Some(ScoreMoment {
        expected,
        std: variance.max(0.0).sqrt(),
    })
}

/// Directional Score verdict on the expected rung: act on a confident high
/// (`expected >= act_above`) or confident low (`expected <= act_below`),
/// review the middle. Degraded decisions cap below `Act`, as in
/// [`decide_verdict`]; invalid bounds or a moment-less decision escalate.
///
/// ```rust
/// use fluent_llm::decision::{decide_score_verdict, Decision, Verdict};
///
/// let d = Decision::from_distribution(
///     "5",
///     vec![("4".to_string(), 0.1), ("5".to_string(), 0.9)],
///     "m".to_string(),
///     1,
///     0,
///     false,
/// )
/// .expect("decision");
/// assert_eq!(decide_score_verdict(&d, 0.5, -1.0), Verdict::Act);
/// ```
#[must_use]
pub fn decide_score_verdict(decision: &Decision, act_above: f64, act_below: f64) -> Verdict {
    let valid = act_above.is_finite() && act_below.is_finite() && act_above > act_below;
    if !valid {
        return Verdict::Escalate;
    }
    let Some(moment) = score_moment(decision) else {
        return Verdict::Escalate;
    };
    let verdict = if moment.expected >= act_above || moment.expected <= act_below {
        Verdict::Act
    } else {
        Verdict::Review
    };
    if decision.degraded && verdict == Verdict::Act {
        Verdict::Review
    } else {
        verdict
    }
}
/// Directional Noul verdict from P(yes) against separate accept/reject
/// thresholds: act on a confident yes (`p >= accept`) or a confident no
/// (`p <= reject`), review the middle. Top-1 confidence alone cannot do
/// this — a 0.95-No and a 0.95-Yes look identical to it.
///
/// ```rust
/// use fluent_llm::decision::{decide_noul_verdict, Decision, Verdict};
///
/// let d = Decision::from_distribution(
///     "No",
///     vec![("Yes".to_string(), 0.05), ("No".to_string(), 0.95)],
///     "m".to_string(),
///     1,
///     0,
///     false,
/// )
/// .expect("decision");
/// assert_eq!(decide_noul_verdict(&d, 0.9, 0.1), Verdict::Act);
/// ```
///
/// Boundaries fire (`>= accept`, `<= reject`), matching the Choice policy.
/// A degraded decision is capped below `Act`, as in [`decide_verdict`].
/// A decision with no `Yes` mass cannot be directed and escalates.
#[must_use]
pub fn decide_noul_verdict(decision: &Decision, accept: f64, reject: f64) -> Verdict {
    let valid = [accept, reject]
        .iter()
        .all(|t| t.is_finite() && (0.0..=1.0).contains(t))
        && accept > reject;
    if !valid {
        return Verdict::Escalate;
    }
    let Some(p) = noul_p_yes(decision) else {
        return Verdict::Escalate;
    };
    let verdict = if p >= accept || p <= reject {
        Verdict::Act
    } else {
        Verdict::Review
    };
    if decision.degraded && verdict == Verdict::Act {
        Verdict::Review
    } else {
        verdict
    }
}
