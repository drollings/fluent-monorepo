use std::fmt::Write as _;
use std::sync::LazyLock;

use regex::Regex;

pub static EMAIL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[a-zA-Z0-9._%+-]+@[a-zA-Z0-9.-]+\.[a-zA-Z]{2,}").unwrap());
pub static API_KEY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(api[_-]?key|apikey|secret|token)\s*[=:]\s*[a-zA-Z0-9_-]{16,}").unwrap()
});
/// Dotted quad with per-octet range checks: `999.999.999.999` is not an
/// address and must not redact (the old `\d{1,3}` form redacted it).
pub static IPV4_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\b(?:25[0-5]|2[0-4][0-9]|1?[0-9]{1,2})\.(?:25[0-5]|2[0-4][0-9]|1?[0-9]{1,2})\.(?:25[0-5]|2[0-4][0-9]|1?[0-9]{1,2})\.(?:25[0-5]|2[0-4][0-9]|1?[0-9]{1,2})\b",
    )
    .unwrap()
});
pub static PHONE_US_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b\d{3}[-.]?\d{3}[-.]?\d{4}\b").unwrap());
pub static CREDIT_CARD_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b\d{4}[-\s]?\d{4}[-\s]?\d{4}[-\s]?\d{4}\b").unwrap());
pub static SSN_US_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b\d{3}-\d{2}-\d{4}\b").unwrap());
pub static NINO_UK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b[A-Z]{2}\d{6}[A-Z]\b").unwrap());
pub static SIN_CA_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b\d{3}-\d{3}-\d{3}\b").unwrap());
pub static BEARER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"Bearer\s+[A-Za-z0-9_\-]{8,}").unwrap());
pub static AWS_KEY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bAKIA[0-9A-Z]{16}\b").unwrap());
/// Bare 32+ alnum run: deliberately overfires (any long token claims a
/// span). Preserved: the deterministic pass proposes, the decision model
/// disposes via `anonymize_with_review(..., Some(&[GenericApiKey]), gate)`
/// and `review_redactions` (fail-closed keep-all, `ReviewGate::deny`
/// default, one metadata-only `ReviewAudit`). Never widen the locked
/// pre-filter to include this label; gate overfire-prone spans only.
pub static GENERIC_API_KEY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b[a-zA-Z0-9]{32,}\b").unwrap());
pub static IPV6_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b([0-9a-fA-F]{1,4}:){7}[0-9a-fA-F]{1,4}\b").unwrap());

use crate::pii_label::PiiLabel;

/// Canonical PII detection patterns.
///
/// The compiled statics above are the single source of truth. This table is
/// derived from them so the names and regex strings can never drift from the
/// compiled patterns used by `anonymize`.
///
/// Exactly 5 of the 12 statics are exposed here — deliberately, not an
/// oversight. `RegexPiiDetector` (the review pre-filter baseline) consumes
/// this table, and widening it would change which spans the pre-filter
/// reports (a behavior change). The other 7 (`NINO_UK`, `SIN_CA`, `BEARER`,
/// `AWS_KEY`, `GENERIC_API_KEY`, `IPV6`, `IPV4`) fire only inside
/// `anonymize`, which references its statics directly. Closing the gap
/// (unifying the two consumers on one table) is a behavior-change proposal,
/// filed separately — see `tests/pii_patterns.rs` for the lock.
#[derive(Clone, Copy)]
pub struct PiiPattern {
    pub name: PiiLabel,
    pub regex: &'static LazyLock<Regex>,
    /// True for the 5-pattern locked baseline consumed by
    /// `RegexPiiDetector`. New detectors opt into the full set via
    /// `PatternSet::All`; the default never widens silently.
    pub locked: bool,
}

/// Which PII table a detector consumes. Additive only: `Locked` is the
/// historical 5-pattern baseline, `All` the full 12-pattern set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PatternSet {
    /// Locked 5-pattern baseline (pre-filter default; behavior frozen).
    #[default]
    Locked,
    /// Full 12-pattern set (explicit opt-in to the wider net).
    All,
}

impl PatternSet {
    /// Table for this set (single home for the locked/all split).
    #[must_use]
    pub fn patterns(self) -> &'static [PiiPattern] {
        match self {
            Self::Locked => locked_patterns(),
            Self::All => &ALL_COMBINED,
        }
    }

    /// Whether `label` belongs to this set (detector filter predicate).
    #[must_use]
    pub fn contains(self, label: PiiLabel) -> bool {
        match self {
            Self::Locked => matches!(
                label,
                PiiLabel::Ssn
                    | PiiLabel::CardNumber
                    | PiiLabel::Email
                    | PiiLabel::Phone
                    | PiiLabel::ApiKey
            ),
            Self::All => true,
        }
    }
}

/// Policy-level selection for PII detectors (proposal-3 name).
///
/// Additive alias over [`PatternSet`]: same two classes, same behavior.
/// `PolicySet::Locked` is the frozen 5-pattern baseline, `PolicySet::All`
/// the explicit 12-pattern opt-in. Converters keep both names usable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PolicySet {
    /// Locked 5-pattern baseline (pre-filter default; behavior frozen).
    #[default]
    Locked,
    /// Full 12-pattern set (explicit opt-in to the wider net).
    All,
}

impl PolicySet {
    /// Table for this policy (delegates to [`PatternSet::patterns`]).
    #[must_use]
    pub fn patterns(self) -> &'static [PiiPattern] {
        PatternSet::from(self).patterns()
    }

    /// Whether `label` belongs to this policy.
    #[must_use]
    pub fn contains(self, label: PiiLabel) -> bool {
        PatternSet::from(self).contains(label)
    }

    /// Policy as the underlying [`PatternSet`].
    #[must_use]
    pub fn as_pattern_set(self) -> PatternSet {
        PatternSet::from(self)
    }
}

impl From<PolicySet> for PatternSet {
    fn from(set: PolicySet) -> Self {
        match set {
            PolicySet::Locked => Self::Locked,
            PolicySet::All => Self::All,
        }
    }
}

impl From<PatternSet> for PolicySet {
    fn from(set: PatternSet) -> Self {
        match set {
            PatternSet::Locked => Self::Locked,
            PatternSet::All => Self::All,
        }
    }
}

/// Select a pattern table explicitly instead of calling `pii_patterns()`
/// vs `pii_patterns_all()` by name.
#[must_use]
pub fn pii_patterns_for(set: PatternSet) -> &'static [PiiPattern] {
    set.patterns()
}

/// Policy-named table selector (delegates to [`pii_patterns_for`]).
#[must_use]
pub fn pii_patterns_for_policy(set: PolicySet) -> &'static [PiiPattern] {
    pii_patterns_for(PatternSet::from(set))
}

/// Locked 5-pattern baseline table (never widened silently).
fn locked_patterns() -> &'static [PiiPattern] {
    static LOCKED: &[PiiPattern] = &[
        PiiPattern {
            name: PiiLabel::Ssn,
            regex: &SSN_US_RE,
            locked: true,
        },
        PiiPattern {
            name: PiiLabel::CardNumber,
            regex: &CREDIT_CARD_RE,
            locked: true,
        },
        PiiPattern {
            name: PiiLabel::Email,
            regex: &EMAIL_RE,
            locked: true,
        },
        PiiPattern {
            name: PiiLabel::Phone,
            regex: &PHONE_US_RE,
            locked: true,
        },
        PiiPattern {
            name: PiiLabel::ApiKey,
            regex: &API_KEY_RE,
            locked: true,
        },
    ];
    LOCKED
}

/// Anonymize-only 7-pattern extension (wider net, explicit opt-in).
fn extra_patterns() -> &'static [PiiPattern] {
    static EXTRA: &[PiiPattern] = &[
        PiiPattern {
            name: PiiLabel::NinoUk,
            regex: &NINO_UK_RE,
            locked: false,
        },
        PiiPattern {
            name: PiiLabel::SinCa,
            regex: &SIN_CA_RE,
            locked: false,
        },
        PiiPattern {
            name: PiiLabel::Bearer,
            regex: &BEARER_RE,
            locked: false,
        },
        PiiPattern {
            name: PiiLabel::AwsKey,
            regex: &AWS_KEY_RE,
            locked: false,
        },
        PiiPattern {
            name: PiiLabel::GenericApiKey,
            regex: &GENERIC_API_KEY_RE,
            locked: false,
        },
        PiiPattern {
            name: PiiLabel::Ipv6,
            regex: &IPV6_RE,
            locked: false,
        },
        PiiPattern {
            name: PiiLabel::Ipv4,
            regex: &IPV4_RE,
            locked: false,
        },
    ];
    EXTRA
}

static ALL_COMBINED: LazyLock<Vec<PiiPattern>> = LazyLock::new(|| {
    locked_patterns()
        .iter()
        .chain(extra_patterns().iter())
        .copied()
        .collect()
});

pub fn pii_patterns() -> &'static [PiiPattern] {
    PatternSet::Locked.patterns()
}

/// Full 12-pattern table (the 5 request-path patterns plus the 7
/// anonymize-only statics), for detectors that opt into the wider net.
///
/// Additive only: [`pii_patterns`] keeps its historical 5-pattern behavior
/// (widening it would change which spans the review pre-filter reports).
/// New detectors choose explicitly: `pii_patterns()` for the locked
/// baseline, `pii_patterns_all()` for the full set.
pub fn pii_patterns_all() -> &'static [PiiPattern] {
    PatternSet::All.patterns()
}

/// A redaction span in the *original* text: byte range plus the table
/// entry that claimed it. Produced by [`find_redaction_spans`]; applied
/// by [`apply_redactions`].
///
/// Canonical span type: [`crate::neutral::PiiSpan`] and [`ScoredSpan`]
/// convert into/out of this shape without replacing it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RedactionSpan {
    /// Byte start in the original text.
    pub start: usize,
    /// Byte end (exclusive) in the original text.
    pub end: usize,
    /// Replacement placeholder when the span is kept.
    pub placeholder: &'static str,
    /// Table label that claimed the span.
    pub label: PiiLabel,
}

impl RedactionSpan {
    /// Slice the span's text out of `source`. `None` when out of bounds.
    #[must_use]
    pub fn slice<'a>(&self, source: &'a str) -> Option<&'a str> {
        source.get(self.start..self.end)
    }
}

/// Scored span: the canonical [`RedactionSpan`] plus detector confidence.
///
/// Unifies [`RedactionSpan`] (engine output, no score) with
/// [`crate::neutral::PiiSpan`] (wire shape, `String` label + `f64` score)
/// without removing either: `RedactionSpan <-> ScoredSpan` converts
/// infallibly (`1.0` default confidence one way, score drop the other),
/// while `PiiSpan` conversions live beside `PiiSpan` in `neutral` (where
/// both shapes are visible) so this module keeps no open-vocabulary import.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScoredSpan(pub RedactionSpan, pub f64);

impl ScoredSpan {
    /// Span with explicit confidence.
    #[must_use]
    pub fn new(span: RedactionSpan, score: f64) -> Self {
        Self(span, score)
    }

    /// Inner canonical span.
    #[must_use]
    pub fn span(self) -> RedactionSpan {
        self.0
    }

    /// Detector confidence (`1.0` regex baseline).
    #[must_use]
    pub fn score(self) -> f64 {
        self.1
    }

    /// Slice the span's text out of `source`.
    #[must_use]
    pub fn slice<'a>(&self, source: &'a str) -> Option<&'a str> {
        self.0.slice(source)
    }
}

impl From<RedactionSpan> for ScoredSpan {
    fn from(span: RedactionSpan) -> Self {
        Self(span, 1.0)
    }
}

impl From<ScoredSpan> for RedactionSpan {
    fn from(scored: ScoredSpan) -> Self {
        scored.0
    }
}

/// One single-pass anonymize engine: the 12 table patterns fused into
/// one alternation (`(?P<p0>…)|(?P<p1>…)|…`) plus the per-branch
/// placeholder/label. Alternation order is the table order, and the
/// `regex` crate's leftmost-first semantics give earlier-starting matches
/// priority. This differs from the old sequential loop, which let a
/// later-starting generic match shadow an earlier-starting specific
/// `api_key=` assignment: the fused scan claims the earlier start.
/// Overlapping inputs like `api_key=<32chars>` therefore redact as
/// `[REDACTED]`, not `[API_KEY]`. One scan instead of twelve.
pub struct CombinedAnonymize {
    regex: Regex,
    placeholders: Vec<&'static str>,
    labels: Vec<PiiLabel>,
}

fn build_combined() -> CombinedAnonymize {
    let actions = anonymize_actions();
    let mut pattern = String::new();
    let mut placeholders = Vec::with_capacity(actions.len());
    let mut labels = Vec::with_capacity(actions.len());
    for (index, action) in actions.iter().enumerate() {
        if index > 0 {
            pattern.push('|');
        }
        // Named groups keep branch identity after the single match.
        let _ = write!(pattern, "(?P<p{index}>{})", action.regex.as_str());
        placeholders.push(action.placeholder);
        labels.push(action.label);
    }
    CombinedAnonymize {
        regex: Regex::new(&pattern).expect("combined PII alternation compiles"),
        placeholders,
        labels,
    }
}

static COMBINED: LazyLock<CombinedAnonymize> = LazyLock::new(build_combined);

/// The fused single-pass engine (built once from [`anonymize_actions`]).
#[must_use]
pub fn anonymize_combined() -> &'static CombinedAnonymize {
    &COMBINED
}

impl CombinedAnonymize {
    /// All claimed spans in original-text order (leftmost match wins;
    /// empty matches are skipped, never looped on). Never panics: a match
    /// without an identifiable branch is skipped with a debug trace and the
    /// cursor advances, so future pattern additions cannot turn a scrub
    /// into a panic.
    #[must_use]
    pub fn spans(&self, text: &str) -> Vec<RedactionSpan> {
        self.spans_with_dropped(text).spans
    }

    /// `spans` plus the number of matches skipped as unidentifiable.
    /// The skip path exists for forward-compatibility, not for current
    /// branches (all current branches name their group).
    #[must_use]
    pub fn spans_with_dropped(&self, text: &str) -> SpansOutcome {
        let mut out = Vec::new();
        let mut skipped = 0usize;
        let mut cursor = 0;
        while cursor <= text.len() {
            let Some(caps) = self.regex.captures_at(text, cursor) else {
                break;
            };
            let Some(mat) = caps.get(0) else {
                skipped += 1;
                cursor = advance_char(text, cursor);
                continue;
            };
            if mat.is_empty() {
                // Zero-width at end: done. Mid-text zero-width cannot
                // arise from these branches, but advance rather than loop.
                if mat.start() >= text.len() {
                    break;
                }
                cursor = advance_char(text, mat.start() + 1);
                continue;
            }
            let branch = (0..self.placeholders.len()).find(|i| {
                caps.name(&format!("p{i}")).is_some_and(|g| {
                    !g.as_str().is_empty() && g.start() == mat.start() && g.end() == mat.end()
                })
            });
            let Some(branch) = branch else {
                tracing::debug!(
                    start = mat.start(),
                    end = mat.end(),
                    "pii combined match without branch; skipping span"
                );
                skipped += 1;
                cursor = advance_char(text, mat.end().max(cursor + 1));
                continue;
            };
            out.push(RedactionSpan {
                start: mat.start(),
                end: mat.end(),
                placeholder: self.placeholders[branch],
                label: self.labels[branch],
            });
            cursor = mat.end();
        }
        SpansOutcome {
            spans: out,
            skipped,
        }
    }
}

/// Outcome of a fused scan: claimed spans plus forward-compat skips.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpansOutcome {
    /// Claimed spans in original-text order.
    pub spans: Vec<RedactionSpan>,
    /// Matches skipped as unidentifiable (zero today).
    pub skipped: usize,
}

fn advance_char(text: &str, mut cursor: usize) -> usize {
    if cursor > text.len() {
        return text.len() + 1;
    }
    if cursor == text.len() {
        return cursor + 1;
    }
    cursor += 1;
    while cursor < text.len() && !text.is_char_boundary(cursor) {
        cursor += 1;
    }
    cursor
}

/// One `anonymize` rewrite: a compiled static plus its stable `[TYPE]`
/// placeholder.
pub struct AnonymizeAction {
    pub name: &'static str,
    pub label: PiiLabel,
    pub regex: &'static LazyLock<Regex>,
    pub placeholder: &'static str,
}

/// The `anonymize` action table: all 12 compiled statics with their
/// placeholders, in the historical application order. Derived beside the
/// statics so the mapping can never drift from them — `anonymize` consumes
/// this table instead of an inline chain, making `pii_patterns.rs` the
/// single pattern home both consumers read (the request-path table above,
/// the rewrite table here).
pub fn anonymize_actions() -> &'static [AnonymizeAction] {
    static ACTIONS: &[AnonymizeAction] = &[
        AnonymizeAction {
            name: "email",
            label: PiiLabel::Email,
            regex: &EMAIL_RE,
            placeholder: "[EMAIL]",
        },
        AnonymizeAction {
            name: "credit_card",
            label: PiiLabel::CardNumber,
            regex: &CREDIT_CARD_RE,
            placeholder: "[CREDIT_CARD]",
        },
        AnonymizeAction {
            name: "ssn_us",
            label: PiiLabel::Ssn,
            regex: &SSN_US_RE,
            placeholder: "[SSN]",
        },
        AnonymizeAction {
            name: "nino_uk",
            label: PiiLabel::NinoUk,
            regex: &NINO_UK_RE,
            placeholder: "[NINO]",
        },
        AnonymizeAction {
            name: "sin_ca",
            label: PiiLabel::SinCa,
            regex: &SIN_CA_RE,
            placeholder: "[SIN]",
        },
        AnonymizeAction {
            name: "bearer",
            label: PiiLabel::Bearer,
            regex: &BEARER_RE,
            placeholder: "[BEARER_TOKEN]",
        },
        AnonymizeAction {
            name: "aws_key",
            label: PiiLabel::AwsKey,
            regex: &AWS_KEY_RE,
            placeholder: "[AWS_KEY]",
        },
        AnonymizeAction {
            name: "generic_api_key",
            label: PiiLabel::GenericApiKey,
            regex: &GENERIC_API_KEY_RE,
            placeholder: "[API_KEY]",
        },
        AnonymizeAction {
            name: "ipv6",
            label: PiiLabel::Ipv6,
            regex: &IPV6_RE,
            placeholder: "[IPv6]",
        },
        AnonymizeAction {
            name: "ipv4",
            label: PiiLabel::Ipv4,
            regex: &IPV4_RE,
            placeholder: "[IP_ADDRESS]",
        },
        AnonymizeAction {
            name: "phone_us",
            label: PiiLabel::Phone,
            regex: &PHONE_US_RE,
            placeholder: "[PHONE]",
        },
        AnonymizeAction {
            name: "api_key",
            label: PiiLabel::ApiKey,
            regex: &API_KEY_RE,
            placeholder: "[REDACTED]",
        },
    ];
    ACTIONS
}

#[cfg(test)]
#[path = "../tests/pii_patterns.rs"]
mod tests;
