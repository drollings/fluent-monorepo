//! Calibration registry: thresholds keyed by decision point, model
//! fingerprint, and question version — stored outside build output, loaded
//! from checked-in corpora.
//!
//! Promotion is fail-closed: `authorize` returns `ShadowOnly` unless an
//! entry matches all three keys AND its gate passed. Ground truth is never
//! model output — every case carries a human-family origin by type
//! construction. Gate floors are explicit per call (`GateParams`).

use serde::{Deserialize, Serialize};

use crate::decision::{Decision, ThresholdSet, Verdict, control_fires, decide_verdict};

/// `CaseOrigin`: where a label came from. There is deliberately no model-output variant:
/// model predictions are measurements to calibrate, never ground truth.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaseOrigin {
    Human,
    HumanReviewed,
    Synthetic,
}

/// Provenance of one labelled case.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseProvenance {
    pub origin: CaseOrigin,
    pub labeller: String,
    pub date: String,
}

impl CaseProvenance {
    /// Human-labelled provenance for fixtures and seeds.
    #[must_use]
    pub fn human(labeller: impl Into<String>, date: impl Into<String>) -> Self {
        Self {
            origin: CaseOrigin::Human,
            labeller: labeller.into(),
            date: date.into(),
        }
    }
}

/// Explicit per-point gate floors. Defaults mirror the shared harness gate
/// (precision ≥ 0.90, FPR ≤ 0.05) plus nonzero recall and zero control fires.
///
/// ```rust
/// use fluent_llm::decision::GateParams;
///
/// let params = GateParams::default();
/// assert!((params.min_precision - 0.90).abs() < 1e-12);
/// assert_eq!(params.max_control_fires, 0);
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GateParams {
    pub min_precision: f64,
    pub max_fpr: f64,
    pub min_recall: f64,
    pub max_control_fires: usize,
    /// Minimum positive cases (`tp + fn`) the corpus must hold: an empty
    /// positive set proves nothing and fails closed.
    pub min_positive_support: usize,
    /// Minimum true positives at the threshold: a bar nobody clears
    /// authorizes nobody.
    pub min_true_positives: usize,
}

impl Default for GateParams {
    fn default() -> Self {
        Self {
            min_precision: 0.90,
            max_fpr: 0.05,
            min_recall: 0.0,
            max_control_fires: 0,
            min_positive_support: 1,
            min_true_positives: 1,
        }
    }
}

/// Gate a threshold with explicit floors (recall strictly above the floor —
/// a never-firing threshold proves nothing).
///
/// ```rust
/// use fluent_llm::decision::{gate_for_point_with, GateParams, CaseProvenance, ScoredCase};
///
/// let provenance = CaseProvenance::human("example", "2026-11-08");
/// let cases = vec![
///     ScoredCase { score: 0.9, expected: true, control: false, provenance: provenance.clone() },
///     ScoredCase { score: 0.1, expected: false, control: false, provenance },
/// ];
/// assert!(gate_for_point_with(&cases, 0.5, &GateParams::default()));
/// ```
#[must_use]
pub fn gate_for_point_with(
    cases: &[crate::decision::ScoredCase],
    threshold: f64,
    params: &GateParams,
) -> bool {
    // Empty or insufficient evidence fails closed here: no positives can
    // pass against the never-act baseline, and the generic
    // empty-denominator math underneath stays untouched.
    if cases.is_empty() {
        return false;
    }
    let report = common_core::calibration::calibrate_threshold(
        cases,
        |c| c.score,
        |c| c.expected,
        threshold,
    );
    report.precision >= params.min_precision
        && report.fpr <= params.max_fpr
        && report.recall > params.min_recall
        && report.tp + report.r#fn >= params.min_positive_support
        && report.tp >= params.min_true_positives
        && control_fires(cases, threshold) <= params.max_control_fires
}

/// Corpus-level provenance (`CorpusProvenance`) for a labelled set.
///
/// ```rust
/// use fluent_llm::decision::CorpusProvenance;
///
/// let provenance = CorpusProvenance {
///     source: "hand labels".to_string(),
///     labeller: "team".to_string(),
///     date: "2026-11-08".to_string(),
///     dataset: String::new(),
/// };
/// assert_eq!(provenance.labeller, "team");
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CorpusProvenance {
    pub source: String,
    pub labeller: String,
    pub date: String,
    /// Hash of the labelled cases the entry was calibrated from.
    /// Empty means unpinned (legacy): rotation cannot be detected.
    #[serde(default)]
    pub dataset: String,
}

/// A labelled corpus on disk: the unit the registry calibrates from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Corpus {
    pub point: String,
    pub model_fingerprint: String,
    pub question_version: u64,
    pub provenance: CorpusProvenance,
    pub cases: Vec<crate::decision::ScoredCase>,
}

/// One gate measurement (`GateReport`), persisted with the thresholds it earned.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GateReport {
    pub threshold: f64,
    pub precision: f64,
    pub recall: f64,
    pub fpr: f64,
    pub support: usize,
    pub control_fires: usize,
    pub passed: bool,
    pub date: String,
}

/// Thresholds plus the gate that earned them, keyed for lookup (`RegistryEntry`).
///
/// Calibrate over a [`Corpus`] (see `RegistryEntry::calibrate`); the
/// round trip is exercised in `tests/decision_registry.rs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegistryEntry {
    pub point: String,
    pub model_fingerprint: String,
    pub question_version: u64,
    pub thresholds: ThresholdSet,
    pub gate: GateReport,
    pub provenance: CorpusProvenance,
    /// Dataset hash this entry was calibrated from. Rotating the
    /// dataset reverts the point to measuring until recalibrated.
    #[serde(default)]
    pub dataset: String,
}

impl RegistryEntry {
    /// Structural record checks, independent of whether the gate passed.
    /// Public fields and JSON deserialization bypass `calibrate_with`, so
    /// every read path re-checks the invariants it assumes.
    pub fn validate_record(&self) -> Result<(), String> {
        if self.point.trim().is_empty() {
            return Err("entry point is empty".to_string());
        }
        if self.model_fingerprint.trim().is_empty() {
            return Err("entry model fingerprint is empty".to_string());
        }
        if !self.gate.threshold.is_finite() || !(0.0..=1.0).contains(&self.gate.threshold) {
            return Err(format!(
                "calibrated threshold {} is outside [0,1]",
                self.gate.threshold
            ));
        }
        for (name, value) in [
            ("precision", self.gate.precision),
            ("recall", self.gate.recall),
            ("fpr", self.gate.fpr),
        ] {
            if !value.is_finite() || !(0.0..=1.0).contains(&value) {
                return Err(format!("gate {name} {value} is outside [0,1]"));
            }
        }
        self.thresholds
            .validate()
            .map_err(|error| format!("shipped thresholds invalid: {error}"))?;
        if self.thresholds.act < self.gate.threshold {
            return Err(format!(
                "shipped act threshold ({}) cannot be looser than calibrated threshold ({})",
                self.thresholds.act, self.gate.threshold
            ));
        }
        Ok(())
    }

    /// A record may authorize task-value use only when it is structurally
    /// valid, its gate passed, and it has measured support.
    pub fn authorizable(&self) -> Result<(), String> {
        self.validate_record()?;
        if !self.gate.passed {
            return Err("gate did not pass".to_string());
        }
        if self.gate.support == 0 {
            return Err("passing entry has no support".to_string());
        }
        Ok(())
    }

    /// Calibrate one threshold over `corpus` with default floors. The entry
    /// records the measurement truthfully — `gate.passed` may be false, in
    /// which case `authorize` still fails closed.
    pub fn calibrate(
        point: &str,
        model_fingerprint: &str,
        question_version: u64,
        corpus: &Corpus,
        threshold: f64,
    ) -> Result<Self, String> {
        Self::calibrate_with(
            point,
            model_fingerprint,
            question_version,
            corpus,
            threshold,
            None,
        )
    }

    /// Calibrate with explicit per-point thresholds mapped from one
    /// operating point: `act`/`review` bound the shipped band. The gate
    /// passes under the default floors; use
    /// [`calibrate_with_params`](Self::calibrate_with_params) for custom
    /// floors.
    pub fn calibrate_with(
        point: &str,
        model_fingerprint: &str,
        question_version: u64,
        corpus: &Corpus,
        threshold: f64,
        thresholds: Option<ThresholdSet>,
    ) -> Result<Self, String> {
        Self::calibrate_with_params(
            point,
            model_fingerprint,
            question_version,
            corpus,
            threshold,
            thresholds,
            &GateParams::default(),
        )
    }

    /// Calibrate with an explicit gate floor set: `gate.passed` reflects
    /// `params`, never a hidden default override.
    pub fn calibrate_with_params(
        point: &str,
        model_fingerprint: &str,
        question_version: u64,
        corpus: &Corpus,
        threshold: f64,
        thresholds: Option<ThresholdSet>,
        params: &GateParams,
    ) -> Result<Self, String> {
        let report = common_core::calibration::calibrate_threshold(
            &corpus.cases,
            |c| c.score,
            |c| c.expected,
            threshold,
        );
        let fires = control_fires(&corpus.cases, threshold);
        let thresholds = thresholds.unwrap_or(ThresholdSet {
            act: threshold,
            review: threshold,
        });
        let entry = Self {
            point: point.to_string(),
            model_fingerprint: model_fingerprint.to_string(),
            question_version,
            thresholds,
            gate: GateReport {
                threshold,
                precision: report.precision,
                recall: report.recall,
                fpr: report.fpr,
                support: report.support,
                control_fires: fires,
                passed: gate_for_point_with(&corpus.cases, threshold, params),
                date: corpus.provenance.date.clone(),
            },
            provenance: corpus.provenance.clone(),
            dataset: corpus.provenance.dataset.clone(),
        };
        entry.validate_record()?;
        Ok(entry)
    }
}

/// Fail-closed authorization (`CalibrationStatus`): calibrated thresholds or shadow-only.
#[derive(Debug, Clone, PartialEq)]
pub enum CalibrationStatus {
    /// Authorized: may steer behavior (side effects gated elsewhere).
    Calibrated(ThresholdSet),
    /// Advisory: may affect ordering and priority only, never side
    /// effects. Same evidence bar as authorized; narrower authority.
    Advisory(ThresholdSet),
    /// Measuring only: never obeyed, never cached as a verdict.
    ShadowOnly { reason: String },
}

impl CalibrationStatus {
    /// Authorized to steer behavior (side effects still gated elsewhere).
    #[must_use]
    pub fn is_calibrated(&self) -> bool {
        matches!(self, Self::Calibrated(_))
    }

    /// Allowed to affect ordering and priority only, never side effects.
    #[must_use]
    pub fn is_advisory(&self) -> bool {
        matches!(self, Self::Advisory(_))
    }

    #[must_use]
    pub fn is_shadow_only(&self) -> bool {
        matches!(self, Self::ShadowOnly { .. })
    }
}

/// Owned threshold registry with JSON persistence.
///
/// ```rust
/// use fluent_llm::decision::CalibrationRegistry;
/// use std::path::PathBuf;
///
/// let registry = CalibrationRegistry::empty();
/// assert_eq!(registry.entries, Vec::new());
/// ```
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CalibrationRegistry {
    pub entries: Vec<RegistryEntry>,
}

impl CalibrationRegistry {
    /// Empty registry: everything fails closed to shadow-only.
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Insert or replace the entry for its (point, fingerprint, version).
    ///
    /// ```rust
    /// use fluent_llm::decision::CalibrationRegistry;
    ///
    /// let mut registry = CalibrationRegistry::empty();
    /// assert!(registry.lookup_unpinned("intent", "fp", 1).is_none());
    /// ```
    pub fn upsert(&mut self, entry: RegistryEntry) {
        self.try_upsert(entry)
            .unwrap_or_else(|error| panic!("invalid registry entry: {error}"));
    }

    /// Fallible `upsert`: rejects structurally invalid records and keeps one
    /// entry per `(point, fingerprint, version)` key (the latest wins).
    pub fn try_upsert(&mut self, entry: RegistryEntry) -> Result<(), String> {
        entry.validate_record()?;
        self.entries.retain(|e| {
            !(e.point == entry.point
                && e.model_fingerprint == entry.model_fingerprint
                && e.question_version == entry.question_version)
        });
        self.entries.push(entry);
        Ok(())
    }

    /// Shared triple-key match: passing entry on all three keys,
    /// dataset ignored. `authorize`/`authorize_advisory` use this
    /// behavior; the dataset-explicit paths add their own pin check.
    fn find_passing(
        &self,
        point: &str,
        model_fingerprint: &str,
        question_version: u64,
    ) -> Option<&RegistryEntry> {
        self.entries.iter().find(|e| {
            e.point == point
                && e.model_fingerprint == model_fingerprint
                && e.question_version == question_version
                && e.authorizable().is_ok()
        })
    }

    /// Look up a passing entry that carries no dataset pin. Dataset-pinned
    /// entries never match here, so this path can never authorize a
    /// rotated dataset.
    #[must_use]
    pub fn lookup_unpinned(
        &self,
        point: &str,
        model_fingerprint: &str,
        question_version: u64,
    ) -> Option<&RegistryEntry> {
        self.entries.iter().find(|e| {
            e.point == point
                && e.model_fingerprint == model_fingerprint
                && e.question_version == question_version
                && e.authorizable().is_ok()
                && e.dataset.is_empty()
        })
    }

    /// Look up a passing entry pinned to `dataset`. A rotated dataset
    /// (or an unpinned query against a pinned entry) misses.
    #[must_use]
    pub fn lookup_pinned(
        &self,
        point: &str,
        model_fingerprint: &str,
        question_version: u64,
        dataset: &str,
    ) -> Option<&RegistryEntry> {
        self.entries.iter().find(|e| {
            e.point == point
                && e.model_fingerprint == model_fingerprint
                && e.question_version == question_version
                && e.authorizable().is_ok()
                && e.dataset == dataset
        })
    }

    /// Load a registry from JSON, validating every record through the same
    /// structural checks `upsert` enforces. Non-passing measurements are
    /// retained (they are shadow evidence); only invalid records are refused.
    pub fn load(path: &std::path::Path) -> Result<Self, String> {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("registry read {}: {e}", path.display()))?;
        let parsed: Self =
            serde_json::from_str(&raw).map_err(|e| format!("registry parse: {e}"))?;
        let mut registry = Self::empty();
        for (index, entry) in parsed.entries.into_iter().enumerate() {
            registry
                .try_upsert(entry)
                .map_err(|error| format!("registry entry {index}: {error}"))?;
        }
        Ok(registry)
    }

    /// Persist atomically (parent created as needed).
    pub fn save(&self, path: &std::path::Path) -> Result<(), String> {
        for (index, entry) in self.entries.iter().enumerate() {
            entry
                .validate_record()
                .map_err(|error| format!("registry entry {index}: {error}"))?;
        }
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("registry mkdir {}: {e}", parent.display()))?;
        }
        let raw =
            serde_json::to_string_pretty(self).map_err(|e| format!("registry encode: {e}"))?;
        common_core::io::write_atomic(path, raw.as_bytes())
            .map_err(|e| format!("registry write {}: {e}", path.display()))
    }

    /// Load a labelled corpus from JSON.
    pub fn load_corpus(path: &std::path::Path) -> Result<Corpus, String> {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("corpus read {}: {e}", path.display()))?;
        serde_json::from_str(&raw).map_err(|e| format!("corpus parse: {e}"))
    }
}

/// Authorize a decision point: passing entry on all three keys yields its
/// thresholds, anything else is shadow-only with the reason named.
///
/// An empty model fingerprint never establishes identity: a model echo
/// carries no trust, so it fails closed like a missing entry. Canaries
/// diagnose drift; they do not grant identity.
///
/// ```rust
/// use fluent_llm::decision::{authorize, CalibrationRegistry};
///
/// let status = authorize(&CalibrationRegistry::empty(), "intent", "fp", 1);
/// assert!(status.is_shadow_only());
/// ```
#[must_use]
pub fn authorize(
    registry: &CalibrationRegistry,
    point: &str,
    model_fingerprint: &str,
    question_version: u64,
) -> CalibrationStatus {
    if point.trim().is_empty() {
        return CalibrationStatus::ShadowOnly {
            reason: "empty decision point establishes no identity".to_string(),
        };
    }
    if model_fingerprint.is_empty() {
        return CalibrationStatus::ShadowOnly {
            reason: "empty model fingerprint establishes no identity".to_string(),
        };
    }
    match registry.find_passing(point, model_fingerprint, question_version) {
        Some(entry) => CalibrationStatus::Calibrated(entry.thresholds),
        None => CalibrationStatus::ShadowOnly {
            reason: format!(
                "no passing calibration for ({point}, {model_fingerprint}, v{question_version})"
            ),
        },
    }
}

/// Strict unpinned authorization: only an entry with no dataset pin can
/// authorize. Dataset-pinned entries are out of band here, so a caller
/// that omits the applicable pin reverts the point to measuring.
#[must_use]
pub fn authorize_unpinned(
    registry: &CalibrationRegistry,
    point: &str,
    model_fingerprint: &str,
    question_version: u64,
) -> CalibrationStatus {
    if point.trim().is_empty() {
        return CalibrationStatus::ShadowOnly {
            reason: "empty decision point establishes no identity".to_string(),
        };
    }
    if model_fingerprint.is_empty() {
        return CalibrationStatus::ShadowOnly {
            reason: "empty model fingerprint establishes no identity".to_string(),
        };
    }
    match registry.lookup_unpinned(point, model_fingerprint, question_version) {
        Some(entry) => CalibrationStatus::Calibrated(entry.thresholds),
        None => CalibrationStatus::ShadowOnly {
            reason: format!(
                "no unpinned passing calibration for ({point}, {model_fingerprint}, v{question_version})"
            ),
        },
    }
}

/// Task-value gate: a confidence bar plus registry authorization.
///
/// `authorizes` returns true only when the decision both clears the
/// calibrated thresholds with a full `Act` verdict **and** the registry
/// authorizes this point. A peaked distribution over the wrong options is
/// still wrong: confidence measures producer self-doubt (concentration of
/// the returned distribution), authorization measures task-value trust
/// earned on labeled cases plus a must-not-fire control group. The
/// degraded cap in `decide_verdict` applies, so uncalibrated text-fallback
/// priors can never authorize.
///
/// ```rust
/// use fluent_llm::decision::{CalibratedGate, CalibrationRegistry, Decision};
///
/// let gate = CalibratedGate::new(
///     "intent".to_string(),
///     "fp".to_string(),
///     1,
///     CalibrationRegistry::empty(),
/// );
/// let peaked = Decision::from_distribution(
///     "B",
///     vec![("B".to_string(), 0.99), ("A".to_string(), 0.01)],
///     "m".to_string(),
///     1,
///     0,
///     false,
/// )
/// .expect("canned");
/// assert!(!gate.authorizes(&peaked));
/// ```
#[derive(Debug, Clone)]
pub struct CalibratedGate {
    /// Decision point this gate authorizes (registry key part).
    pub point: String,
    /// Model fingerprint this gate authorizes (registry key part).
    /// Must be the actual trusted fingerprint, never a model echo:
    /// empty fingerprints fail closed.
    pub model_fingerprint: String,
    /// Question version this gate authorizes (registry key part:
    /// rubric/version binding).
    pub question_version: u64,
    /// Owned registry snapshot read at authorization time.
    pub registry: CalibrationRegistry,
    /// Applicable dataset pin (`None` = unpinned legacy lookup).
    /// When set, authorization requires the passing entry to record
    /// this exact dataset hash.
    pub dataset: Option<String>,
}

impl CalibratedGate {
    /// Bind a point, model fingerprint, and version to a registry snapshot.
    #[must_use]
    pub fn new(
        point: String,
        model_fingerprint: String,
        question_version: u64,
        registry: CalibrationRegistry,
    ) -> Self {
        Self {
            point,
            model_fingerprint,
            question_version,
            registry,
            dataset: None,
        }
    }

    /// Bind an applicable dataset pin: authorization additionally
    /// requires the passing entry to record this dataset hash.
    #[must_use]
    pub fn with_dataset(mut self, dataset: impl Into<String>) -> Self {
        self.dataset = Some(dataset.into());
        self
    }

    /// Authorize one decision for task-value use: the registry must hold a
    /// passing entry on all bound keys (including the dataset pin when
    /// set), the decision's `question_id` must equal the bound point, and
    /// the decision must earn `Act` at that entry's shipped thresholds.
    /// Anything else fails closed to false — uncalibrated, advisory-only,
    /// identity-mismatched, and degraded decisions never authorize.
    ///
    /// A `dataset: None` gate is strict unpinned: an entry carrying a
    /// dataset pin is out of band until `.with_dataset` supplies it.
    #[must_use]
    pub fn authorizes(&self, decision: &Decision) -> bool {
        if self.point.trim().is_empty()
            || decision.question_id != self.point
            || decision.question_version != self.question_version
        {
            return false;
        }
        let status = match &self.dataset {
            Some(dataset) => authorize_pinned(
                &self.registry,
                &self.point,
                &self.model_fingerprint,
                self.question_version,
                dataset,
            ),
            None => authorize_unpinned(
                &self.registry,
                &self.point,
                &self.model_fingerprint,
                self.question_version,
            ),
        };
        let CalibrationStatus::Calibrated(thresholds) = status else {
            return false;
        };
        decide_verdict(decision, &thresholds) == Verdict::Act
    }
}

/// Advisory authorization: a passing entry on all three keys yields
/// ordering-and-priority-only authority, never side-effect authority.
/// Same evidence bar as `authorize`; narrower grant. Empty fingerprints
/// fail closed like a missing entry.
#[must_use]
pub fn authorize_advisory(
    registry: &CalibrationRegistry,
    point: &str,
    model_fingerprint: &str,
    question_version: u64,
) -> CalibrationStatus {
    if point.trim().is_empty() {
        return CalibrationStatus::ShadowOnly {
            reason: "empty decision point establishes no identity".to_string(),
        };
    }
    if model_fingerprint.is_empty() {
        return CalibrationStatus::ShadowOnly {
            reason: "empty model fingerprint establishes no identity".to_string(),
        };
    }
    match registry.find_passing(point, model_fingerprint, question_version) {
        Some(entry) => CalibrationStatus::Advisory(entry.thresholds),
        None => CalibrationStatus::ShadowOnly {
            reason: format!(
                "no passing calibration for ({point}, {model_fingerprint}, v{question_version})"
            ),
        },
    }
}

/// Dataset-pinned authorization: the passing entry must additionally
/// record the expected dataset hash. Rotating the dataset (or asking
/// with an unpinned expectation against a pinned entry) reverts the
/// point to measuring until recalibrated. Empty fingerprints fail
/// closed.
#[must_use]
pub fn authorize_pinned(
    registry: &CalibrationRegistry,
    point: &str,
    model_fingerprint: &str,
    question_version: u64,
    dataset: &str,
) -> CalibrationStatus {
    if point.trim().is_empty() {
        return CalibrationStatus::ShadowOnly {
            reason: "empty decision point establishes no identity".to_string(),
        };
    }
    if model_fingerprint.is_empty() {
        return CalibrationStatus::ShadowOnly {
            reason: "empty model fingerprint establishes no identity".to_string(),
        };
    }
    match registry.lookup_pinned(point, model_fingerprint, question_version, dataset) {
        Some(entry) => CalibrationStatus::Calibrated(entry.thresholds),
        None => CalibrationStatus::ShadowOnly {
            reason: format!(
                "no passing calibration for ({point}, {model_fingerprint}, v{question_version}) on this dataset"
            ),
        },
    }
}
