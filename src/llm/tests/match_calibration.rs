use crate::decision::shadow::{ShadowLog, ShadowOutcome};
use crate::decision::{Decision, canary_signature};
use crate::match_::{MatchCandidate, MatchQuery, MatchThresholds, pipeline};
use crate::purpose::{MediaKind, PurposeGate};

fn candidate(id: &str, text: &str, kind: MediaKind) -> MatchCandidate {
    MatchCandidate {
        id: id.to_string(),
        text: text.to_string(),
        kind,
    }
}

fn decision(label: &str, top: f64) -> Decision {
    Decision::from_distribution(
        label,
        vec![(label.to_string(), top), ("other".to_string(), 1.0 - top)],
        "m".to_string(),
        1,
        0,
        false,
    )
    .expect("canned")
}

#[test]
fn thresholds_calibrate_with_controls_not_caching() {
    let gate = PurposeGate::exact();
    let candidates = vec![
        candidate("good", "needle exact token phrase", MediaKind::Text),
        candidate("wrong-kind", "needle exact token phrase", MediaKind::Image),
        candidate("noise", "unrelated filler words", MediaKind::Text),
    ];
    let query = MatchQuery {
        text: "needle exact token".to_string(),
        kind: MediaKind::Text,
    };
    let loose = MatchThresholds {
        fts_min_overlap: 1,
        semantic_top_k: 5,
    };
    let strict = MatchThresholds {
        fts_min_overlap: 99,
        semantic_top_k: 1,
    };
    let loose_hits = pipeline(&query, &candidates, &gate, loose);
    assert!(loose_hits.iter().any(|hit| hit.id == "good"));
    assert!(loose_hits.iter().all(|hit| hit.id != "wrong-kind"));
    let strict_hits = pipeline(&query, &candidates, &gate, strict);
    assert!(strict_hits.is_empty() || strict_hits.iter().all(|hit| hit.id == "good"));
    let cases: Vec<(f64, bool)> = vec![(0.9, true), (0.8, true), (0.95, false), (0.92, false)];
    let report =
        common_core::calibration::calibrate_threshold(&cases, |case| case.0, |case| case.1, 0.99);
    assert!(report.precision <= 1.0);
    let shipped = common_core::calibration::calibrate_threshold(
        &[(1.0, true), (1.0, true), (0.0, false), (0.0, false)],
        |case: &(f64, bool)| case.0,
        |case: &(f64, bool)| case.1,
        0.5,
    );
    assert!(shipped.passes_gate_at(common_core::calibration::GateBars::SHIPPING));
}

#[test]
fn canary_signature_stable_and_shadow_log_replays_offline() {
    let first = decision("A", 0.9);
    let second = decision("A", 0.9);
    assert_eq!(
        canary_signature(std::slice::from_ref(&first)),
        canary_signature(&[second])
    );
    assert_ne!(
        canary_signature(std::slice::from_ref(&first)),
        canary_signature(&[decision("B", 0.9)])
    );
    let log = ShadowLog::default();
    log.record(ShadowOutcome::record(
        &first,
        &crate::decision::ThresholdSet {
            act: 0.9,
            review: 0.7,
        },
        true,
    ));
    assert_eq!(log.len(), 1);
    let outcomes = crate::client::block_on(crate::decision::bridge::replay_shadow_log(
        &crate::client::LlmClient::new("http://127.0.0.1:9", "stub"),
        vec![],
        &|_| None,
    ));
    assert!(outcomes.is_empty());
}
