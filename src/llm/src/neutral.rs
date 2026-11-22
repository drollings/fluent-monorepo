//! Neutral consumer types shared by every backend.
//!
//! Moved here from [`crate::backend`] so backend consumers share one
//! definition. Backend crates keep re-exporting these paths; the shapes
//! below are the single source of truth.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

// ─── Neutral consumer types ─────────────────────────────────────────────────

/// A detected PII span: byte offsets into the scanned text, the label (the
/// regex pattern name or the token-classification label, e.g.
/// `"credential.password"`), and the detector's confidence.
///
/// `label` stays `String` on the wire so open-vocabulary producers keep
/// working. `score` is confidence (regex `1.0`, classifier average), never
/// redaction task-value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PiiSpan {
    /// Byte offset of the span's start within the scanned text.
    pub start: usize,
    /// Byte offset of the span's end within the scanned text.
    pub end: usize,
    /// The PII label (`ssn`, `credential.api_key`, …).
    pub label: String,
    /// The detector's confidence (regex baseline: `1.0`; classifier: the
    /// softmax probability of the span's tokens, averaged).
    pub score: f64,
}

impl PiiSpan {
    /// A span from byte offsets and a label, with the given confidence.
    #[must_use]
    pub fn new(start: usize, end: usize, label: impl Into<String>, score: f64) -> Self {
        Self {
            start,
            end,
            label: label.into(),
            score,
        }
    }

    /// A span from a closed-vocabulary label.
    #[must_use]
    pub fn with_label(
        start: usize,
        end: usize,
        label: crate::pii_label::PiiLabel,
        score: f64,
    ) -> Self {
        Self::new(start, end, label.as_str(), score)
    }

    /// Span from the canonical [`crate::pii_patterns::RedactionSpan`]
    /// (confidence `1.0`). Delegates to `From<RedactionSpan>`.
    #[must_use]
    pub fn from_redaction(span: crate::pii_patterns::RedactionSpan) -> Self {
        Self::from(span)
    }

    /// Span from the canonical scored shape. Delegates to `From<ScoredSpan>`.
    #[must_use]
    pub fn from_scored(scored: crate::pii_patterns::ScoredSpan) -> Self {
        Self::from(scored)
    }

    /// Parse the wire `label` into the closed `PiiLabel` vocabulary.
    pub fn label_enum(
        &self,
    ) -> Result<crate::pii_label::PiiLabel, crate::pii_label::PiiLabelParseError> {
        self.label.parse()
    }

    /// Slice the span's text out of `source`. `None` when out of bounds.
    #[must_use]
    pub fn slice<'a>(&self, source: &'a str) -> Option<&'a str> {
        source.get(self.start..self.end)
    }
}

/// Infallible wire conversion: canonical span becomes a `1.0`-confidence
/// `PiiSpan` (label via `PiiLabel::as_str`).
impl From<crate::pii_patterns::RedactionSpan> for PiiSpan {
    fn from(span: crate::pii_patterns::RedactionSpan) -> Self {
        Self::with_label(span.start, span.end, span.label, 1.0)
    }
}

/// Infallible wire conversion: scored span keeps its confidence.
impl From<crate::pii_patterns::ScoredSpan> for PiiSpan {
    fn from(scored: crate::pii_patterns::ScoredSpan) -> Self {
        let span = scored.span();
        Self::with_label(span.start, span.end, span.label, scored.score())
    }
}

fn placeholder_for(label: crate::pii_label::PiiLabel) -> Option<&'static str> {
    crate::pii_patterns::anonymize_actions()
        .iter()
        .find(|action| action.label == label)
        .map(|action| action.placeholder)
}

/// Fallible canonical conversion: open-vocabulary `PiiSpan` back to the
/// closed [`crate::pii_patterns::RedactionSpan`]. Fails when the wire
/// label is outside [`crate::pii_label::PiiLabel`] (classifier labels like
/// `credential.password` have no canonical placeholder).
impl TryFrom<PiiSpan> for crate::pii_patterns::RedactionSpan {
    type Error = crate::pii_label::PiiLabelParseError;

    fn try_from(span: PiiSpan) -> Result<Self, Self::Error> {
        let label: crate::pii_label::PiiLabel = span.label.parse()?;
        let placeholder = placeholder_for(label).unwrap_or("[REDACTED]");
        Ok(Self {
            start: span.start,
            end: span.end,
            placeholder,
            label,
        })
    }
}

/// Fallible scored conversion: `PiiSpan` back to
/// [`crate::pii_patterns::ScoredSpan`] (placeholder looked up, score kept).
impl TryFrom<PiiSpan> for crate::pii_patterns::ScoredSpan {
    type Error = crate::pii_label::PiiLabelParseError;

    fn try_from(span: PiiSpan) -> Result<Self, Self::Error> {
        let score = span.score;
        let inner = crate::pii_patterns::RedactionSpan::try_from(span)?;
        Ok(Self(inner, score))
    }
}

/// A PII detection failure. The review pre-filter treats every error as an
/// empty span set (fail-open — never a job drop and never a rejection).
#[derive(Debug, thiserror::Error)]
pub enum PiiError {
    #[error("PII classifier inference failed: {0}")]
    Inference(String),
}

/// The PII detection seam: `dyn` at the request boundary, concrete impls
/// inside.
pub trait PiiSpanDetector: Send + Sync {
    /// Detect PII spans in `text`. Errors are fail-open at the boundary —
    /// the caller maps an error to an empty span set, never to a job drop.
    fn detect(&self, text: &str) -> Result<Vec<PiiSpan>, PiiError>;
}

/// The deterministic PII baseline: wraps the canonical
/// [`crate::pii_patterns`] table (never a duplicated pattern list) and
/// reports every regex match as a `PiiSpan` at the pattern's byte offsets
/// with confidence `1.0`. Always available — no model, no feature gate,
/// fail-open by construction.
#[derive(Debug, Clone, Default)]
pub struct RegexPiiDetector;

impl PiiSpanDetector for RegexPiiDetector {
    fn detect(&self, text: &str) -> Result<Vec<PiiSpan>, PiiError> {
        ScopedRegexPiiDetector::locked().detect(text)
    }
}

/// PII detector over an explicit [`PatternSet`]. `RegexPiiDetector` is the
/// locked-baseline alias; use `ScopedRegexPiiDetector::all()` to opt into
/// the wider net. Additive: no existing call site changes behavior.
///
/// Single-scan engine: every `detect` runs the fused
/// `anonymize_combined().spans()` pass once and filters by set, so locked
/// vs all differ only in the label allowlist (never in scan count).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScopedRegexPiiDetector {
    set: crate::pii_patterns::PatternSet,
}

impl ScopedRegexPiiDetector {
    /// Locked 5-pattern baseline (same output as `RegexPiiDetector`).
    #[must_use]
    pub fn locked() -> Self {
        Self::for_set(crate::pii_patterns::PatternSet::Locked)
    }

    /// Full 12-pattern set (explicit wider-net opt-in).
    #[must_use]
    pub fn all() -> Self {
        Self::for_set(crate::pii_patterns::PatternSet::All)
    }

    /// Explicit table selection.
    #[must_use]
    pub fn for_set(set: crate::pii_patterns::PatternSet) -> Self {
        Self { set }
    }

    /// Explicit policy selection (delegates to [`Self::for_set`]).
    #[must_use]
    pub fn for_policy(policy: crate::pii_patterns::PolicySet) -> Self {
        Self::for_set(crate::pii_patterns::PatternSet::from(policy))
    }

    /// Current table selection.
    #[must_use]
    pub fn set(self) -> crate::pii_patterns::PatternSet {
        self.set
    }

    /// Current selection as [`crate::pii_patterns::PolicySet`].
    #[must_use]
    pub fn policy(self) -> crate::pii_patterns::PolicySet {
        crate::pii_patterns::PolicySet::from(self.set)
    }
}

impl PiiSpanDetector for ScopedRegexPiiDetector {
    fn detect(&self, text: &str) -> Result<Vec<PiiSpan>, PiiError> {
        // One fused scan; the set only filters labels. Locked keeps the
        // frozen 5-pattern baseline, All keeps the full 12-pattern net.
        let spans = crate::pii_patterns::anonymize_combined().spans(text);
        Ok(spans
            .into_iter()
            .filter(|span| self.set.contains(span.label))
            .map(PiiSpan::from)
            .collect())
    }
}

/// What kind of parse residual a sentence (or span) carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResidualKind {
    /// A sentence whose parse was uncertain below the confidence floor.
    Disambiguation,
    /// A PII-shaped span.
    PiiSpan,
    /// A PROPN span with no resolved entity.
    EntityLink,
    /// A parse whose dependency structure wants correction.
    ParseCorrection,
    /// A span worth a concept-level summary.
    ConceptSummary,
}

/// A deterministic parse residual: the sentence/span the deterministic layer
/// was unsure about, plus byte span and structured context.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Residual {
    pub kind: ResidualKind,
    /// Optional byte span into the source request text.
    pub span: Option<(usize, usize)>,
    /// The sentence or span text the overlay scores.
    pub text: String,
    /// Structured context the producer attached.
    #[serde(default)]
    pub meta: serde_json::Value,
}

impl Residual {
    /// A disambiguation residual over a sentence.
    #[must_use]
    pub fn disambiguation(sentence: impl Into<String>) -> Self {
        Self {
            kind: ResidualKind::Disambiguation,
            span: None,
            text: sentence.into(),
            meta: serde_json::Value::Object(Default::default()),
        }
    }
}

/// The result of running an overlay over a residual.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverlayContribution {
    pub kind: ResidualKind,
    /// The overlay's primary score, when the contribution is score-shaped.
    pub score: Option<f64>,
    /// Structured payload (e.g. `{"route_hints": [...]}` for disambiguation).
    #[serde(default)]
    pub payload: serde_json::Value,
}

/// An overlay failure. The overlay stage treats every error as skip-and-log
/// (fail-open enrichment, never a gate).
#[derive(Debug, thiserror::Error)]
pub enum OverlayError {
    #[error("overlay inference failed: {0}")]
    Inference(String),
    #[error("overlay rejected the residual: {0}")]
    Rejected(String),
}

/// A `ResidualOverlay` consumes residuals of one [`ResidualKind`] and produces
/// contributions. `dyn` at the request boundary.
pub trait ResidualOverlay: Send + Sync {
    /// The residual kind this overlay consumes.
    fn kind(&self) -> ResidualKind;

    /// Score the residual. Errors are fail-open at the stage boundary.
    fn run(&self, residual: &Residual) -> Result<OverlayContribution, OverlayError>;
}

/// A route the disambiguation overlay scores against: its config key and the
/// description the prompt line is built from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteLabel {
    pub route: String,
    pub description: String,
}

/// The entity-link scoring seam: given a span text, return ranked
/// `(entity_id, score)` candidates. Generic over the entity-id type so this
/// neutral crate stays free of domain imports; consumers instantiate it with
/// their interlingua id (e.g. `EntityLinkScorer<InterlinguaId>` at the router
/// seam). A scorer that yields no candidates is fail-open.
pub type EntityLinkScorer<EntityId = u64> = Arc<dyn Fn(&str) -> Vec<(EntityId, f64)> + Send + Sync>;
