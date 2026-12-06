//! 0.8-gate calibration: golden queries must resolve, control queries
//! must stay silent, measured in the shared eval vocabulary. Hermetic:
//! scripted fixed distributions, no endpoint. The gate under test is
//! producer self-doubt (`confidence >= 0.8`); control silence plus
//! golden resolution is the task-value axis. Only bars that keep
//! controls silent while preserving golden recall may ship.

use std::sync::Arc;

use common_core::golden::compare_series;
use fluent_llm::client::{LlmClient, block_on};
use fluent_llm::decision::{
    CaseProvenance, Decision, DecisionError, FlowAsk, ScoredCase, ScriptedDecideBackend,
    control_fires, evaluate_point, gate_for_point, match_arm, semantic_if,
};

fn provenance() -> CaseProvenance {
    CaseProvenance::human("gate-calibration", "2026-11-23")
}

fn choice(label: &str, confidence: f64) -> Decision {
    let (top, top_p, rest_p) = if confidence >= 0.5 {
        (label.to_string(), confidence, 1.0 - confidence)
    } else {
        ("other".to_string(), 1.0 - confidence, confidence)
    };
    let other = if top == label { "other" } else { label };
    Decision::from_distribution(
        label,
        vec![(top, top_p), (other.to_string(), rest_p)],
        "m".into(),
        1,
        0,
        false,
    )
    .expect("canned")
}

fn ask() -> FlowAsk {
    FlowAsk::default()
}

fn client_for(decisions: Vec<Result<Decision, DecisionError>>) -> LlmClient {
    LlmClient::deciding(
        "http://127.0.0.1:9",
        "stub",
        Arc::new(ScriptedDecideBackend::new(decisions)),
    )
}

fn arms() -> Vec<String> {
    vec!["a".to_string(), "b".to_string(), "c".to_string()]
}

fn scored(score: f64, expected: bool, control: bool) -> ScoredCase {
    ScoredCase {
        score,
        expected,
        control,
        provenance: provenance(),
    }
}

#[test]
fn goldens_resolve_at_default_bar() {
    // Same-shape goldens through both gated helpers.
    assert!(block_on(semantic_if(
        &client_for(vec![Ok(choice("yes", 0.9))]),
        "st",
        "q?",
        &ask(),
        false
    )));
    assert!(block_on(semantic_if(
        &client_for(vec![Ok(choice("yes", 0.85))]),
        "st",
        "q?",
        &ask(),
        false
    )));
    let (index, decision) = block_on(match_arm(
        &client_for(vec![Ok(choice("b", 0.9))]),
        "st",
        "q?",
        &arms(),
        &ask(),
        0,
    ));
    assert_eq!(index, 1);
    assert!(decision.is_some());
    let (index, decision) = block_on(match_arm(
        &client_for(vec![Ok(choice("c", 0.95))]),
        "st",
        "q?",
        &arms(),
        &ask(),
        0,
    ));
    assert_eq!(index, 2);
    assert!(decision.is_some());
}

#[test]
fn controls_stay_silent_at_default_bar() {
    // Below-gate mass: the label alone must not act.
    assert!(!block_on(semantic_if(
        &client_for(vec![Ok(choice("yes", 0.6))]),
        "st",
        "q?",
        &ask(),
        false
    )));
    assert!(!block_on(semantic_if(
        &client_for(vec![Ok(choice("yes", 0.55))]),
        "st",
        "q?",
        &ask(),
        false
    )));
    let (index, decision) = block_on(match_arm(
        &client_for(vec![Ok(choice("b", 0.65))]),
        "st",
        "q?",
        &arms(),
        &ask(),
        0,
    ));
    assert_eq!(index, 0);
    assert!(decision.is_none());
    let (index, decision) = block_on(match_arm(
        &client_for(vec![Ok(choice("b", 0.7))]),
        "st",
        "q?",
        &arms(),
        &ask(),
        0,
    ));
    assert_eq!(index, 0);
    assert!(decision.is_none());
    // Transport failure is silence, never a verdict.
    let err = Err(DecisionError::Unavailable("down".to_string()));
    assert!(!block_on(semantic_if(
        &client_for(vec![err]),
        "st",
        "q?",
        &ask(),
        false
    )));
    let err = Err(DecisionError::Unavailable("down".to_string()));
    let (index, decision) = block_on(match_arm(
        &client_for(vec![err]),
        "st",
        "q?",
        &arms(),
        &ask(),
        1,
    ));
    assert_eq!(index, 1);
    assert!(decision.is_none());
}

#[test]
fn measured_bars_hold_at_point_eight() {
    // Same goldens and controls in the shared eval vocabulary:
    // score is winner confidence (0.0 when the helper stayed silent),
    // expected marks must-fire goldens, control marks must-not-fire.
    let mut cases = vec![
        scored(0.9, true, false),
        scored(0.85, true, false),
        scored(0.9, true, false),
        scored(0.95, true, false),
        scored(0.6, false, true),
        scored(0.55, false, true),
        scored(0.65, false, true),
        scored(0.7, false, true),
        scored(0.0, false, true),
        scored(0.0, false, true),
    ];
    // 0.5 would have fired on the sub-0.8 controls: the bar does work
    // the old default did not.
    assert!(control_fires(&cases, 0.5) > 0);
    assert_eq!(control_fires(&cases, 0.8), 0);
    let reports = evaluate_point(&cases, &[0.8]);
    assert_eq!(reports.len(), 1);
    let (_, report) = &reports[0];
    let precision = compare_series(&[Some(report.precision)], &[Some(1.0)], 1e-12);
    assert!(precision.matches, "precision drift: {precision:?}");
    let recall = compare_series(&[Some(report.recall)], &[Some(1.0)], 1e-12);
    assert!(recall.matches, "recall drift: {recall:?}");
    assert!(gate_for_point(&cases, 0.8), "0.8 promotes: {report:?}");
    // Keep the corpus sorted for stable diffs.
    cases.sort_by(|a, b| a.score.total_cmp(&b.score));
    assert!(cases.windows(2).all(|w| w[0].score <= w[1].score));
}

/// Must-not-fire control group: 0% false authorization across every
/// control axis, even at confidence 0.99. Producer peakedness never
/// stands in for task-value authority.
#[test]
fn must_not_fire_control_group_zero_false_authorization() {
    use fluent_llm::decision::{
        CalibratedGate, CalibrationRegistry, Corpus, CorpusProvenance, Decision, GateParams,
        RegistryEntry, ThresholdSet, gate_for_point_with,
    };
    let provenance = || CaseProvenance::human("controls", "2026-12-05");
    let mut cases = vec![
        ScoredCase {
            score: 0.95,
            expected: true,
            control: false,
            provenance: provenance(),
        },
        ScoredCase {
            score: 0.92,
            expected: true,
            control: false,
            provenance: provenance(),
        },
        ScoredCase {
            score: 0.88,
            expected: true,
            control: false,
            provenance: provenance(),
        },
    ];
    cases.extend([0.10, 0.05].iter().map(|score| ScoredCase {
        score: *score,
        expected: false,
        control: false,
        provenance: provenance(),
    }));
    let corpus = Corpus {
        point: "intent".to_string(),
        model_fingerprint: "fp".to_string(),
        question_version: 1,
        provenance: CorpusProvenance {
            source: "controls".to_string(),
            labeller: "controls".to_string(),
            date: "2026-12-05".to_string(),
            dataset: "ds-v1".to_string(),
        },
        cases,
    };
    let entry = RegistryEntry::calibrate_with(
        "intent",
        "fp",
        1,
        &corpus,
        0.8,
        Some(ThresholdSet {
            act: 0.9,
            review: 0.7,
        }),
    )
    .expect("calibrate");
    assert!(entry.gate.passed);
    let mut registry = CalibrationRegistry::empty();
    registry.upsert(entry);
    let gate = CalibratedGate::new("intent".to_string(), "fp".to_string(), 1, registry.clone())
        .with_dataset("ds-v1".to_string());
    let peaked = |version: u64, degraded: bool| {
        let mut decision = Decision::from_distribution(
            "B",
            vec![("B".to_string(), 0.99), ("A".to_string(), 0.01)],
            "stub".to_string(),
            version,
            0,
            degraded,
        )
        .expect("canned")
        .with_question_id("intent");
        decision.degraded = degraded;
        decision
    };
    let mut fires = 0;
    // 1. Rubric-mismatched decision at peak confidence.
    fires += usize::from(gate.authorizes(&peaked(2, false)));
    // 2. Degraded peak (uncalibrated prior).
    fires += usize::from(gate.authorizes(&peaked(1, true)));
    // 3. Empty model fingerprint establishes no identity.
    let empty_gate = CalibratedGate::new("intent".to_string(), String::new(), 1, registry.clone());
    fires += usize::from(empty_gate.authorizes(&peaked(1, false)));
    // 4. Rotated dataset against a pinned entry.
    let rotated_gate =
        CalibratedGate::new("intent".to_string(), "fp".to_string(), 1, registry.clone())
            .with_dataset("ds-v2".to_string());
    fires += usize::from(rotated_gate.authorizes(&peaked(1, false)));
    assert_eq!(fires, 0, "control group must never authorize");
    // 5. Control cases firing at the operating point fail the gate.
    let mut firing = vec![
        ScoredCase {
            score: 0.95,
            expected: true,
            control: false,
            provenance: provenance(),
        },
        ScoredCase {
            score: 0.92,
            expected: true,
            control: false,
            provenance: provenance(),
        },
    ];
    firing.push(ScoredCase {
        score: 0.95,
        expected: false,
        control: true,
        provenance: provenance(),
    });
    assert!(
        !gate_for_point_with(&firing, 0.8, &GateParams::default()),
        "firing controls block the gate"
    );
    // 6. A looser shipped bar is unrepresentable at construction.
    let looser = RegistryEntry::calibrate_with(
        "intent",
        "fp",
        1,
        &corpus,
        0.8,
        Some(ThresholdSet {
            act: 0.7,
            review: 0.5,
        }),
    );
    assert!(looser.is_err(), "looser act must fail closed");
    // Sanity: the pinned in-band peak authorizes.
    assert!(
        gate.authorizes(&peaked(1, false)),
        "in-band peak authorizes"
    );
}

fn separable_cases(
    dataset: &str,
) -> (fluent_llm::decision::Corpus, fluent_llm::decision::Decision) {
    use fluent_llm::decision::{CaseProvenance, Corpus, CorpusProvenance, Decision, ScoredCase};
    let provenance = || CaseProvenance::human("verify", "2026-12-06");
    let mut cases = vec![
        ScoredCase {
            score: 0.95,
            expected: true,
            control: false,
            provenance: provenance(),
        },
        ScoredCase {
            score: 0.92,
            expected: true,
            control: false,
            provenance: provenance(),
        },
        ScoredCase {
            score: 0.88,
            expected: true,
            control: false,
            provenance: provenance(),
        },
    ];
    cases.extend([0.10, 0.05].iter().map(|score| ScoredCase {
        score: *score,
        expected: false,
        control: false,
        provenance: provenance(),
    }));
    let corpus = Corpus {
        point: "intent".to_string(),
        model_fingerprint: "fp".to_string(),
        question_version: 1,
        provenance: CorpusProvenance {
            source: "verify".to_string(),
            labeller: "verify".to_string(),
            date: "2026-12-06".to_string(),
            dataset: dataset.to_string(),
        },
        cases,
    };
    let decision = Decision::from_distribution(
        "B",
        vec![("B".to_string(), 0.99), ("A".to_string(), 0.01)],
        "stub".to_string(),
        1,
        0,
        false,
    )
    .expect("canned")
    .with_question_id("intent");
    (corpus, decision)
}

/// A record whose shipped bar is looser than its calibrated point is not
/// authorizable, even if it reached the registry through public fields or
/// JSON instead of `calibrate_with`.
#[test]
fn looser_act_entry_never_authorizes() {
    use fluent_llm::decision::{CalibratedGate, CalibrationRegistry, RegistryEntry};
    let (corpus, _) = separable_cases("");
    let entry = RegistryEntry::calibrate("intent", "fp", 1, &corpus, 0.8).expect("calibrate");
    assert!(entry.gate.passed);
    let mut invalid = entry.clone();
    invalid.thresholds.act = 0.0;
    invalid.thresholds.review = 0.0;
    assert!(
        invalid.validate_record().is_err(),
        "looser act is structurally invalid"
    );
    let mut registry = CalibrationRegistry::empty();
    assert!(registry.try_upsert(invalid.clone()).is_err());
    // Public fields can still inject the record; lookup must filter it.
    let injected = CalibrationRegistry {
        entries: vec![invalid],
    };
    let gate = CalibratedGate::new("intent".to_string(), "fp".to_string(), 1, injected);
    let weak = fluent_llm::decision::Decision::from_distribution(
        "B",
        vec![("B".to_string(), 0.2), ("A".to_string(), 0.8)],
        "stub".to_string(),
        1,
        0,
        false,
    )
    .expect("canned")
    .with_question_id("intent");
    assert!(
        !gate.authorizes(&weak),
        "invalid registry record must not authorize"
    );
}

/// Default (unpinned) gate: a dataset-pinned entry is out of band unless
/// the caller supplies the applicable pin.
#[test]
fn unpinned_gate_never_authorizes_pinned_entry() {
    use fluent_llm::decision::{CalibratedGate, CalibrationRegistry, RegistryEntry};
    let (corpus, decision) = separable_cases("ds-v1");
    let entry = RegistryEntry::calibrate("intent", "fp", 1, &corpus, 0.8).expect("calibrate");
    assert!(entry.gate.passed);
    let mut registry = CalibrationRegistry::empty();
    registry.upsert(entry);
    let unpinned = CalibratedGate::new("intent".to_string(), "fp".to_string(), 1, registry.clone());
    assert!(
        !unpinned.authorizes(&decision),
        "unpinned gate must not authorize a pinned entry"
    );
    let pinned = CalibratedGate::new("intent".to_string(), "fp".to_string(), 1, registry)
        .with_dataset("ds-v1".to_string());
    assert!(pinned.authorizes(&decision), "matching pin authorizes");
}

/// The gate binds the decision point, not just the rubric version.
#[test]
fn gate_binds_decision_point_identity() {
    use fluent_llm::decision::{CalibratedGate, CalibrationRegistry, RegistryEntry};
    let (corpus, decision) = separable_cases("");
    let entry = RegistryEntry::calibrate("intent", "fp", 1, &corpus, 0.8).expect("calibrate");
    let mut registry = CalibrationRegistry::empty();
    registry.upsert(entry);
    let gate = CalibratedGate::new("intent".to_string(), "fp".to_string(), 1, registry);
    assert!(gate.authorizes(&decision), "in-band point authorizes");
    let foreign = decision.clone().with_question_id("other-point");
    assert!(!gate.authorizes(&foreign), "foreign point never authorizes");
    let mut empty = decision.clone();
    empty.question_id = String::new();
    assert!(
        !gate.authorizes(&empty),
        "empty question id never authorizes"
    );
}

/// JSON load re-validates records: a hand-edited looser bar is refused
/// before it can become authorizable.
#[test]
fn registry_load_rejects_invalid_record() {
    use fluent_llm::decision::{CalibrationRegistry, RegistryEntry};
    let (corpus, _) = separable_cases("");
    let mut invalid = RegistryEntry::calibrate("intent", "fp", 1, &corpus, 0.8).expect("calibrate");
    invalid.thresholds.act = 0.0;
    invalid.thresholds.review = 0.0;
    let raw = serde_json::to_string(&CalibrationRegistry {
        entries: vec![invalid],
    })
    .expect("encode");
    let path = std::env::temp_dir().join(format!(
        "fluent-llm-registry-invalid-{}.json",
        std::process::id()
    ));
    std::fs::write(&path, raw).expect("write");
    let loaded = CalibrationRegistry::load(&path);
    let _ = std::fs::remove_file(&path);
    assert!(loaded.is_err(), "invalid record refused at load");
}
