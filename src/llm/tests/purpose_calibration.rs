use crate::decision::{CalibrationRegistry, CaseProvenance, ScoredCase, authorize};
use crate::purpose::{MediaKind, PurposeGate};

struct Fixture {
    candidate: MediaKind,
    node: MediaKind,
    confidence: f64,
    expected: bool,
}

fn pinned_fixtures() -> Vec<Fixture> {
    vec![
        Fixture {
            candidate: MediaKind::Text,
            node: MediaKind::Text,
            confidence: 0.91,
            expected: true,
        },
        Fixture {
            candidate: MediaKind::Image,
            node: MediaKind::Image,
            confidence: 0.88,
            expected: true,
        },
        Fixture {
            candidate: MediaKind::Code,
            node: MediaKind::Code,
            confidence: 0.74,
            expected: true,
        },
        Fixture {
            candidate: MediaKind::Image,
            node: MediaKind::Text,
            confidence: 0.99,
            expected: false,
        },
        Fixture {
            candidate: MediaKind::Text,
            node: MediaKind::Image,
            confidence: 0.97,
            expected: false,
        },
        Fixture {
            candidate: MediaKind::Audio,
            node: MediaKind::Text,
            confidence: 0.95,
            expected: false,
        },
        Fixture {
            candidate: MediaKind::Video,
            node: MediaKind::Tabular,
            confidence: 0.93,
            expected: false,
        },
        Fixture {
            candidate: MediaKind::Tabular,
            node: MediaKind::Text,
            confidence: 0.92,
            expected: false,
        },
    ]
}

#[test]
fn gate_rejects_wrong_kind_even_when_confident() {
    let gate = PurposeGate::exact();
    for fixture in pinned_fixtures() {
        let allowed = gate.allows(&fixture.candidate, &fixture.node);
        assert_eq!(
            allowed, fixture.expected,
            "kind gate must ignore confidence"
        );
        if !fixture.expected {
            assert!(
                fixture.confidence > 0.9,
                "control must include high-confidence negatives"
            );
        }
    }
}

#[test]
fn calibration_passes_shipping_bars_with_human_provenance() {
    let gate = PurposeGate::exact();
    let provenance = CaseProvenance::human("purpose-cal", "2026-11-21");
    let cases: Vec<ScoredCase> = pinned_fixtures()
        .iter()
        .map(|fixture| ScoredCase {
            score: if gate.allows(&fixture.candidate, &fixture.node) {
                1.0
            } else {
                0.0
            },
            expected: fixture.expected,
            control: !fixture.expected,
            provenance: provenance.clone(),
        })
        .collect();
    let report = common_core::calibration::calibrate_threshold(
        &cases,
        |case| case.score,
        |case| case.expected,
        0.5,
    );
    assert!(report.passes_gate_at(common_core::calibration::GateBars::SHIPPING));
    assert!((report.precision - 1.0).abs() < 1e-12);
    assert!((report.recall - 1.0).abs() < 1e-12);
    assert!(report.fpr.abs() < 1e-12);
    assert!(cases.iter().all(
        |case| case.provenance.origin == crate::decision::CaseOrigin::Human
            || case.provenance.origin == crate::decision::CaseOrigin::HumanReviewed
    ));
}

#[test]
fn empty_registry_stays_shadow_only_until_green() {
    let status = authorize(&CalibrationRegistry::empty(), "purpose.gate", "test-fp", 1);
    assert!(
        status.is_shadow_only(),
        "nothing persists or caches before calibration"
    );
}
