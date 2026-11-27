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
