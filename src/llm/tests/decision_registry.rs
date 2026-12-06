//! Calibration registry tests (tests-first).

use fluent_llm::decision::{
    CalibrationRegistry, CaseOrigin, CaseProvenance, GateParams, RegistryEntry, authorize,
    authorize_pinned,
};
use std::path::PathBuf;

fn seed_corpus_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("calibration/seed_intent.json")
}

#[test]
fn seed_corpus_loads_with_human_provenance_only() {
    let corpus = CalibrationRegistry::load_corpus(&seed_corpus_path()).expect("seed corpus");
    assert_eq!(corpus.point, "intent");
    assert!(!corpus.cases.is_empty(), "expected non-empty");
    // Ground truth is never model output: every case carries a human-family
    // origin by type construction, pinned here against relabelling.
    for case in &corpus.cases {
        assert!(
            matches!(
                case.provenance.origin,
                CaseOrigin::Human | CaseOrigin::HumanReviewed | CaseOrigin::Synthetic
            ),
            "non-human origin: {:?}",
            case.provenance.origin
        );
    }
}

#[test]
fn empty_registry_fails_closed_to_shadow_only() {
    let registry = CalibrationRegistry::empty();
    let status = authorize(&registry, "intent", "fp-1", 1);
    assert!(status.is_shadow_only(), "got {status:?}");
}

/// Empty, control-only, and never-fire evidence never passes: the gate
/// needs a non-vacuous positive result against the never-act baseline,
/// and control fires always block. Confident-wrong (high score on a
/// negative) fails precision.
#[test]
fn vacuous_and_hostile_evidence_never_passes() {
    use fluent_llm::decision::{ScoredCase, gate_for_point};
    let human = || CaseProvenance::human("pin", "2026-12-05");
    // Empty: no positives, no trust.
    assert!(!gate_for_point(&[], 0.5));
    // Control-only: must-not-fire group with no positives.
    let control_only = vec![
        ScoredCase {
            score: 0.10,
            expected: false,
            control: true,
            provenance: human(),
        },
        ScoredCase {
            score: 0.05,
            expected: false,
            control: true,
            provenance: human(),
        },
    ];
    assert!(!gate_for_point(&control_only, 0.0));
    // Never-fire: positives exist but the threshold fires on nothing.
    let never_fire = vec![
        ScoredCase {
            score: 0.40,
            expected: true,
            control: false,
            provenance: human(),
        },
        ScoredCase {
            score: 0.10,
            expected: false,
            control: false,
            provenance: human(),
        },
    ];
    assert!(!gate_for_point(&never_fire, 0.9));
    // Confident-wrong: a peaked negative destroys precision.
    let mut confident_wrong = vec![
        ScoredCase {
            score: 0.95,
            expected: true,
            control: false,
            provenance: human(),
        },
        ScoredCase {
            score: 0.92,
            expected: true,
            control: false,
            provenance: human(),
        },
        ScoredCase {
            score: 0.10,
            expected: false,
            control: false,
            provenance: human(),
        },
    ];
    confident_wrong.push(ScoredCase {
        score: 0.99,
        expected: false,
        control: false,
        provenance: human(),
    });
    assert!(!gate_for_point(&confident_wrong, 0.8));
}

/// A passing measured threshold paired with a failing shipped threshold
/// fails closed: the entry earns `Act` only at its shipped band, so a
/// decision between the two bars reviews instead of acting.
#[test]
fn measured_pass_with_failing_shipped_bar_does_not_authorize() {
    use fluent_llm::decision::{CalibratedGate, Corpus, CorpusProvenance, ScoredCase};
    let human = || CaseProvenance::human("pin", "2026-12-05");
    let mut cases = vec![
        ScoredCase {
            score: 0.95,
            expected: true,
            control: false,
            provenance: human(),
        },
        ScoredCase {
            score: 0.92,
            expected: true,
            control: false,
            provenance: human(),
        },
        ScoredCase {
            score: 0.88,
            expected: true,
            control: false,
            provenance: human(),
        },
    ];
    cases.extend([0.10, 0.05].iter().map(|score| ScoredCase {
        score: *score,
        expected: false,
        control: false,
        provenance: human(),
    }));
    let corpus = Corpus {
        point: "intent".to_string(),
        model_fingerprint: "fp".to_string(),
        question_version: 1,
        provenance: CorpusProvenance {
            source: "pin".to_string(),
            labeller: "pin".to_string(),
            date: "2026-12-05".to_string(),
            dataset: String::new(),
        },
        cases,
    };
    // Measured at 0.8 the corpus passes; shipped act at 0.99 does not
    // fire on a 0.9 decision.
    let entry = RegistryEntry::calibrate_with(
        "intent",
        "fp",
        1,
        &corpus,
        0.8,
        Some(fluent_llm::decision::ThresholdSet {
            act: 0.99,
            review: 0.7,
        }),
    )
    .expect("calibrate");
    assert!(entry.gate.passed, "measured 0.8 passes");
    let mut registry = CalibrationRegistry::empty();
    registry.upsert(entry);
    let gate = CalibratedGate::new("intent".to_string(), "fp".to_string(), 1, registry);
    let mid = fluent_llm::decision::Decision::from_distribution(
        "B",
        vec![("B".to_string(), 0.9), ("A".to_string(), 0.1)],
        "stub".to_string(),
        1,
        0,
        false,
    )
    .expect("canned")
    .with_question_id("intent");
    assert!(
        !gate.authorizes(&mid),
        "shipped 0.99 bar must fail a 0.9 decision"
    );
}

/// Degraded high-confidence decisions never authorize: the verdict cap
/// holds them below `Act` however peaked the distribution.
#[test]
fn degraded_confident_decision_never_authorizes() {
    use fluent_llm::decision::{CalibratedGate, Corpus, CorpusProvenance, ScoredCase};
    let human = || CaseProvenance::human("pin", "2026-12-05");
    let mut cases = vec![
        ScoredCase {
            score: 0.95,
            expected: true,
            control: false,
            provenance: human(),
        },
        ScoredCase {
            score: 0.92,
            expected: true,
            control: false,
            provenance: human(),
        },
        ScoredCase {
            score: 0.88,
            expected: true,
            control: false,
            provenance: human(),
        },
    ];
    cases.extend([0.10, 0.05].iter().map(|score| ScoredCase {
        score: *score,
        expected: false,
        control: false,
        provenance: human(),
    }));
    let corpus = Corpus {
        point: "intent".to_string(),
        model_fingerprint: "fp".to_string(),
        question_version: 1,
        provenance: CorpusProvenance {
            source: "pin".to_string(),
            labeller: "pin".to_string(),
            date: "2026-12-05".to_string(),
            dataset: String::new(),
        },
        cases,
    };
    let entry = RegistryEntry::calibrate("intent", "fp", 1, &corpus, 0.8).expect("calibrate");
    assert!(entry.gate.passed);
    let mut registry = CalibrationRegistry::empty();
    registry.upsert(entry);
    let gate = CalibratedGate::new("intent".to_string(), "fp".to_string(), 1, registry);
    let mut peaked = fluent_llm::decision::Decision::from_distribution(
        "B",
        vec![("B".to_string(), 0.99), ("A".to_string(), 0.01)],
        "stub".to_string(),
        1,
        0,
        false,
    )
    .expect("canned")
    .with_question_id("intent");
    peaked.degraded = true;
    assert!(!gate.authorizes(&peaked), "degraded never authorizes");
}

/// Identity mismatch fails closed: model, version, and dataset pins all
/// bind. A model echo (wrong fingerprint) never establishes identity.
#[test]
fn identity_mismatch_fails_closed() {
    use fluent_llm::decision::{
        CalibratedGate, Corpus, CorpusProvenance, ScoredCase, authorize_pinned,
    };
    let human = || CaseProvenance::human("pin", "2026-12-05");
    let mut cases = vec![
        ScoredCase {
            score: 0.95,
            expected: true,
            control: false,
            provenance: human(),
        },
        ScoredCase {
            score: 0.92,
            expected: true,
            control: false,
            provenance: human(),
        },
        ScoredCase {
            score: 0.88,
            expected: true,
            control: false,
            provenance: human(),
        },
    ];
    cases.extend([0.10, 0.05].iter().map(|score| ScoredCase {
        score: *score,
        expected: false,
        control: false,
        provenance: human(),
    }));
    let corpus = Corpus {
        point: "intent".to_string(),
        model_fingerprint: "fp-real".to_string(),
        question_version: 1,
        provenance: CorpusProvenance {
            source: "pin".to_string(),
            labeller: "pin".to_string(),
            date: "2026-12-05".to_string(),
            dataset: "ds-v1".to_string(),
        },
        cases,
    };
    let entry = RegistryEntry::calibrate("intent", "fp-real", 1, &corpus, 0.8).expect("calibrate");
    assert!(entry.gate.passed);
    let mut registry = CalibrationRegistry::empty();
    registry.upsert(entry);
    let winner = fluent_llm::decision::Decision::from_distribution(
        "B",
        vec![("B".to_string(), 0.95), ("A".to_string(), 0.05)],
        "stub".to_string(),
        1,
        0,
        false,
    )
    .expect("canned")
    .with_question_id("intent");
    // Wrong fingerprint (model echo): no authority.
    let echo_gate = CalibratedGate::new(
        "intent".to_string(),
        "fp-echo".to_string(),
        1,
        registry.clone(),
    );
    assert!(!echo_gate.authorizes(&winner));
    // Wrong version: no authority.
    let version_gate = CalibratedGate::new(
        "intent".to_string(),
        "fp-real".to_string(),
        2,
        registry.clone(),
    );
    assert!(!version_gate.authorizes(&winner));
    // Empty fingerprint never establishes identity.
    let empty_gate = CalibratedGate::new("intent".to_string(), String::new(), 1, registry.clone());
    assert!(!empty_gate.authorizes(&winner));
    // Dataset rotation reverts to measuring until recalibrated.
    assert!(authorize_pinned(&registry, "intent", "fp-real", 1, "ds-v1").is_calibrated());
    assert!(authorize_pinned(&registry, "intent", "fp-real", 1, "ds-v2").is_shadow_only());
}

#[test]
fn registry_round_trip_and_lookup() {
    let corpus = CalibrationRegistry::load_corpus(&seed_corpus_path()).expect("seed");
    let entry = RegistryEntry::calibrate("intent", "fp-test", 1, &corpus, 0.5).expect("calibrate");
    assert!(entry.gate.passed);
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("registry.json");
    let mut registry = CalibrationRegistry::empty();
    registry.upsert(entry);
    registry.save(&path).expect("save");
    // Emission is real JSON, re-readable without this crate's types.
    let raw = std::fs::read_to_string(&path).expect("read back");
    let parsed: serde_json::Value = serde_json::from_str(&raw).expect("json");
    assert!(parsed.get("entries").and_then(|e| e.as_array()).is_some());
    let loaded = CalibrationRegistry::load(&path).expect("load");
    let status = authorize(&loaded, "intent", "fp-test", 1);
    assert!(status.is_calibrated());
    // Wrong fingerprint or version fails closed.
    assert!(authorize(&loaded, "intent", "fp-other", 1).is_shadow_only());
    assert!(authorize(&loaded, "intent", "fp-test", 2).is_shadow_only());
    assert!(authorize(&loaded, "other-point", "fp-test", 1).is_shadow_only());
}

/// Dataset-explicit lookup: `lookup_unpinned` never returns a
/// dataset-pinned entry (so it can never authorize a rotated dataset),
/// while the legacy `authorize` path keeps its exact three-key behavior
/// and the pinned path requires the exact dataset.
#[test]
fn unpinned_lookup_never_authorizes_rotated_dataset() {
    let corpus = CalibrationRegistry::load_corpus(&seed_corpus_path()).expect("seed");
    let mut pinned =
        RegistryEntry::calibrate("intent", "fp-test", 1, &corpus, 0.5).expect("calibrate");
    pinned.dataset = "ds-v1".to_string();
    let mut registry = CalibrationRegistry::empty();
    registry.upsert(pinned);
    assert!(registry.lookup_unpinned("intent", "fp-test", 1).is_none());
    // Legacy `authorize` keeps its three-key behavior byte-identically.
    assert!(authorize(&registry, "intent", "fp-test", 1).is_calibrated());
    assert!(authorize_pinned(&registry, "intent", "fp-test", 1, "ds-v1").is_calibrated());
    assert!(authorize_pinned(&registry, "intent", "fp-test", 1, "ds-v2").is_shadow_only());

    let plain = RegistryEntry::calibrate("intent", "fp-test", 1, &corpus, 0.5).expect("calibrate");
    assert!(plain.dataset.is_empty(), "expected empty");
    let mut registry2 = CalibrationRegistry::empty();
    registry2.upsert(plain);
    assert!(registry2.lookup_unpinned("intent", "fp-test", 1).is_some());
    assert!(authorize(&registry2, "intent", "fp-test", 1).is_calibrated());
}

#[test]
fn gate_params_make_recall_floor_explicit() {
    use fluent_llm::decision::{ScoredCase, gate_for_point_with};
    let provenance = fluent_llm::decision::CaseProvenance::human("test", "2026-11-08");
    let mk = |score: f64, expected: bool| ScoredCase {
        score,
        expected,
        control: false,
        provenance: provenance.clone(),
    };
    // Recall 0.5 at threshold 0.5: default floor passes, explicit 0.9 blocks.
    let cases = vec![mk(0.95, true), mk(0.30, true), mk(0.10, false)];
    // Default floor (>0 recall) passes this firing threshold.
    assert!(fluent_llm::decision::gate_for_point(&cases, 0.5));
    // An explicit higher floor blocks it.
    let strict = GateParams {
        min_recall: 0.9,
        ..GateParams::default()
    };
    assert!(!gate_for_point_with(&cases, 0.5, &strict));
}

/// A decision produced under a different rubric version never authorizes,
/// however peaked its distribution: version binds the evidence.
#[test]
fn decision_version_mismatch_never_authorizes() {
    use fluent_llm::decision::{CalibratedGate, Corpus, CorpusProvenance, ScoredCase};
    let human = || CaseProvenance::human("pin", "2026-12-05");
    let mut cases = vec![
        ScoredCase {
            score: 0.95,
            expected: true,
            control: false,
            provenance: human(),
        },
        ScoredCase {
            score: 0.92,
            expected: true,
            control: false,
            provenance: human(),
        },
        ScoredCase {
            score: 0.88,
            expected: true,
            control: false,
            provenance: human(),
        },
    ];
    cases.extend([0.10, 0.05].iter().map(|score| ScoredCase {
        score: *score,
        expected: false,
        control: false,
        provenance: human(),
    }));
    let corpus = Corpus {
        point: "intent".to_string(),
        model_fingerprint: "fp".to_string(),
        question_version: 1,
        provenance: CorpusProvenance {
            source: "pin".to_string(),
            labeller: "pin".to_string(),
            date: "2026-12-05".to_string(),
            dataset: String::new(),
        },
        cases,
    };
    let entry = RegistryEntry::calibrate("intent", "fp", 1, &corpus, 0.8).expect("calibrate");
    assert!(entry.gate.passed);
    let mut registry = CalibrationRegistry::empty();
    registry.upsert(entry);
    let gate = CalibratedGate::new("intent".to_string(), "fp".to_string(), 1, registry);
    let peaked = |version: u64| {
        fluent_llm::decision::Decision::from_distribution(
            "B",
            vec![("B".to_string(), 0.99), ("A".to_string(), 0.01)],
            "stub".to_string(),
            version,
            0,
            false,
        )
        .expect("canned")
        .with_question_id("intent")
    };
    assert!(gate.authorizes(&peaked(1)), "in-band version authorizes");
    assert!(
        !gate.authorizes(&peaked(2)),
        "rubric-v2 decision fails a v1 gate"
    );
    assert!(
        !gate.authorizes(&peaked(0)),
        "rubric-v0 decision fails a v1 gate"
    );
}

/// A shipped `act` looser than the calibrated operating point is
/// unrepresentable: construction fails instead of shipping an unverified bar.
#[test]
fn looser_shipped_act_fails_at_construction() {
    use fluent_llm::decision::{Corpus, CorpusProvenance, ScoredCase, ThresholdSet};
    let human = || CaseProvenance::human("pin", "2026-12-05");
    let mut cases = vec![
        ScoredCase {
            score: 0.95,
            expected: true,
            control: false,
            provenance: human(),
        },
        ScoredCase {
            score: 0.92,
            expected: true,
            control: false,
            provenance: human(),
        },
        ScoredCase {
            score: 0.85,
            expected: true,
            control: false,
            provenance: human(),
        },
    ];
    cases.extend([0.10, 0.05].iter().map(|score| ScoredCase {
        score: *score,
        expected: false,
        control: false,
        provenance: human(),
    }));
    let corpus = Corpus {
        point: "intent".to_string(),
        model_fingerprint: "fp".to_string(),
        question_version: 1,
        provenance: CorpusProvenance {
            source: "pin".to_string(),
            labeller: "pin".to_string(),
            date: "2026-12-05".to_string(),
            dataset: String::new(),
        },
        cases,
    };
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
    assert!(looser.is_err(), "looser act must not construct: {looser:?}");
    // Equal and stricter shipped bars stay constructible.
    assert!(
        RegistryEntry::calibrate_with(
            "intent",
            "fp",
            1,
            &corpus,
            0.8,
            Some(ThresholdSet {
                act: 0.8,
                review: 0.5
            }),
        )
        .is_ok()
    );
    assert!(
        RegistryEntry::calibrate_with(
            "intent",
            "fp",
            1,
            &corpus,
            0.8,
            Some(ThresholdSet {
                act: 0.99,
                review: 0.7
            }),
        )
        .is_ok()
    );
}

/// Positive task-value group: a calibrated operating point with a
/// shipped bar at or above it authorizes in-band decisions, with
/// measured precision, FPR, and recall on the bar.
#[test]
fn task_value_positive_group_authorizes_in_band() {
    use fluent_llm::decision::{
        CalibratedGate, Corpus, CorpusProvenance, ScoredCase, ThresholdSet,
    };
    let human = || CaseProvenance::human("pin", "2026-12-05");
    let mut cases = vec![
        ScoredCase {
            score: 0.95,
            expected: true,
            control: false,
            provenance: human(),
        },
        ScoredCase {
            score: 0.92,
            expected: true,
            control: false,
            provenance: human(),
        },
        ScoredCase {
            score: 0.88,
            expected: true,
            control: false,
            provenance: human(),
        },
        ScoredCase {
            score: 0.85,
            expected: true,
            control: false,
            provenance: human(),
        },
    ];
    cases.extend([0.10, 0.05, 0.20].iter().map(|score| ScoredCase {
        score: *score,
        expected: false,
        control: false,
        provenance: human(),
    }));
    let corpus = Corpus {
        point: "intent".to_string(),
        model_fingerprint: "fp".to_string(),
        question_version: 1,
        provenance: CorpusProvenance {
            source: "pin".to_string(),
            labeller: "pin".to_string(),
            date: "2026-12-05".to_string(),
            dataset: String::new(),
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
            act: 0.8,
            review: 0.5,
        }),
    )
    .expect("calibrate");
    assert!(entry.gate.passed);
    assert!(
        entry.gate.precision >= 0.90,
        "precision: {}",
        entry.gate.precision
    );
    assert!(entry.gate.fpr <= 0.05, "fpr: {}", entry.gate.fpr);
    assert!(entry.gate.recall > 0.0, "recall: {}", entry.gate.recall);
    let mut registry = CalibrationRegistry::empty();
    registry.upsert(entry);
    let gate = CalibratedGate::new("intent".to_string(), "fp".to_string(), 1, registry);
    let valid = fluent_llm::decision::Decision::from_distribution(
        "B",
        vec![("B".to_string(), 0.95), ("A".to_string(), 0.05)],
        "stub".to_string(),
        1,
        0,
        false,
    )
    .expect("canned")
    .with_question_id("intent");
    assert!(gate.authorizes(&valid), "in-band valid decision authorizes");
    // The checked-in seed corpus calibrates on the same bar.
    let seed = CalibrationRegistry::load_corpus(&seed_corpus_path()).expect("seed");
    let seed_entry =
        RegistryEntry::calibrate("intent", "fp-seed", 1, &seed, 0.5).expect("seed calibrate");
    assert!(seed_entry.gate.passed);
    assert!(seed_entry.gate.precision >= 0.90);
    assert!(seed_entry.gate.fpr <= 0.05);
    assert!(seed_entry.gate.recall > 0.0);
}

#[test]
fn zero_positive_support_fails_closed() {
    use fluent_llm::decision::{GateParams, ScoredCase, gate_for_point_with};
    let provenance = fluent_llm::decision::CaseProvenance::human("test", "2026-11-08");
    let mk = |score: f64| ScoredCase {
        score,
        expected: false,
        control: false,
        provenance: provenance.clone(),
    };
    // Negative-only evidence: no positives to earn a bar, so the gate
    // refuses even a perfect-looking separation.
    let cases = vec![mk(0.10), mk(0.20), mk(0.05)];
    assert!(!gate_for_point_with(&cases, 0.5, &GateParams::default()));
    // All-false expected with a control flag is equally supportless.
    let ctrls: Vec<ScoredCase> = cases
        .into_iter()
        .map(|mut c| {
            c.control = true;
            c
        })
        .collect();
    assert!(!gate_for_point_with(&ctrls, 0.5, &GateParams::default()));
}

#[test]
fn calibrate_with_params_honors_custom_floors() {
    use fluent_llm::decision::{
        Corpus, CorpusProvenance, GateParams, RegistryEntry, ScoredCase, ThresholdSet,
    };
    let provenance = fluent_llm::decision::CaseProvenance::human("test", "2026-11-08");
    let mk = |score: f64, expected: bool| ScoredCase {
        score,
        expected,
        control: false,
        provenance: provenance.clone(),
    };
    let corpus = Corpus {
        point: "intent".to_string(),
        model_fingerprint: "fp".to_string(),
        question_version: 1,
        provenance: CorpusProvenance {
            source: "test".to_string(),
            labeller: "test".to_string(),
            date: "2026-11-08".to_string(),
            dataset: String::new(),
        },
        cases: vec![mk(0.95, true), mk(0.30, true), mk(0.10, false)],
    };
    // Default floors pass this firing threshold.
    let entry = RegistryEntry::calibrate_with_params(
        "intent",
        "fp",
        1,
        &corpus,
        0.5,
        Some(ThresholdSet {
            act: 0.9,
            review: 0.5,
        }),
        &GateParams::default(),
    )
    .expect("calibrate");
    assert!(entry.gate.passed, "default floors pass");
    // A stricter true-positive floor fails the same evidence.
    let strict = RegistryEntry::calibrate_with_params(
        "intent",
        "fp",
        1,
        &corpus,
        0.5,
        Some(ThresholdSet {
            act: 0.9,
            review: 0.5,
        }),
        &GateParams {
            min_true_positives: 2,
            ..GateParams::default()
        },
    )
    .expect("calibrate");
    assert!(!strict.gate.passed, "custom floors refuse thin support");
    // calibrate_with delegates to the default floors (no hidden override).
    let plain = RegistryEntry::calibrate("intent", "fp", 1, &corpus, 0.5).expect("calibrate");
    assert_eq!(plain.gate.passed, entry.gate.passed);
}
