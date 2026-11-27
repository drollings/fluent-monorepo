//! Navigator calibration: goldens resolve, controls stay silent.
//! Hermetic scripted backends; confidence is producer self-doubt,
//! control silence plus golden resolution is task-value.

use std::sync::Arc;

use fluent_llm::decision::{
    CaseProvenance, Decision, ScoredCase, control_fires, evaluate_point, gate_for_point,
};

use crate::read::navigator::scope_via_match;

fn provenance() -> CaseProvenance {
    CaseProvenance::human("navigator-calibration", "2026-11-23")
}

fn decision_for(label: &str, top: f64) -> Decision {
    let other = if label == "alpha" { "beta" } else { "alpha" };
    Decision::from_distribution(
        label,
        vec![(label.to_string(), top), (other.to_string(), 1.0 - top)],
        "decision".to_string(),
        1,
        0,
        false,
    )
    .expect("decision")
}

fn client_for(
    decisions: Vec<Result<Decision, fluent_llm::decision::DecisionError>>,
) -> fluent_llm::client::LlmClient {
    fluent_llm::client::LlmClient::deciding(
        "http://127.0.0.1",
        "decision",
        Arc::new(fluent_llm::decision::ScriptedDecideBackend::new(decisions)),
    )
}

fn crates() -> Vec<String> {
    vec!["alpha".to_string(), "beta".to_string()]
}

#[test]
fn wired_scope_goldens_resolve_controls_silent() {
    // Distinct queries per case: the shared cache keys on query text, so
    // reusing one query across scripted backends would serve the first
    // answer to every later case (test-harness artifact, not a product
    // collision — production backends answer the same query identically).
    let goldens = [0.95, 0.92];
    for (i, top) in goldens.iter().enumerate() {
        let client = client_for(vec![Ok(decision_for("alpha", *top))]);
        let got = fluent_llm::client::block_on(scope_via_match(
            &client,
            &format!("where is alpha golden {i}"),
            &["alpha".to_string()],
            &crates(),
            None,
        ));
        assert_eq!(got.as_deref(), Some("alpha"));
    }
    let controls = [0.6, 0.55, 0.0];
    for (i, top) in controls.iter().enumerate() {
        let outcome = if *top == 0.0 {
            Err(fluent_llm::decision::DecisionError::Unavailable(
                "down".to_string(),
            ))
        } else {
            Ok(decision_for("alpha", *top))
        };
        let client = client_for(vec![outcome]);
        let got = fluent_llm::client::block_on(scope_via_match(
            &client,
            &format!("where is alpha control {i}"),
            &["alpha".to_string()],
            &crates(),
            None,
        ));
        assert_eq!(got, None, "control {top} must stay silent");
    }
}

#[test]
fn wired_scope_bars_hold_in_shared_eval() {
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
            score: 0.6,
            expected: false,
            control: true,
            provenance: provenance(),
        },
        ScoredCase {
            score: 0.55,
            expected: false,
            control: true,
            provenance: provenance(),
        },
        ScoredCase {
            score: 0.0,
            expected: false,
            control: true,
            provenance: provenance(),
        },
    ];
    assert!(control_fires(&cases, 0.5) > 0);
    assert_eq!(control_fires(&cases, 0.9), 0);
    let reports = evaluate_point(&cases, &[0.9]);
    assert_eq!(reports.len(), 1);
    let (_, report) = &reports[0];
    assert!(report.precision >= 0.9, "{report:?}");
    assert!(gate_for_point(&cases, 0.9), "{report:?}");
    cases.sort_by(|a, b| a.score.total_cmp(&b.score));
    assert!(cases.windows(2).all(|w| w[0].score <= w[1].score));
}

fn tournament_crates() -> Vec<String> {
    (0..12).map(|i| format!("crate{i:02}")).collect()
}

#[test]
fn over_cap_ballots_tournament_instead_of_truncating() {
    // Twelve crates exceed one question: the shared hierarchical core
    // chunks [10, 2], then the winners. Scripted winners per round.
    let scripted = vec![
        Ok(decision_for("crate03", 0.95)),
        Ok(decision_for("crate10", 0.95)),
        Ok(decision_for("crate03", 0.95)),
    ];
    let client = client_for(scripted);
    let got = fluent_llm::client::block_on(scope_via_match(
        &client,
        "where does tournament scope resolve",
        &["scope".to_string()],
        &tournament_crates(),
        None,
    ));
    assert_eq!(got.as_deref(), Some("crate03"));
}

#[test]
fn tournament_control_stays_silent_on_low_confidence() {
    // Same ballot, weak final: below-gate resolves None, never a guess.
    let scripted = vec![
        Ok(decision_for("crate03", 0.95)),
        Ok(decision_for("crate10", 0.95)),
        Ok(decision_for("crate10", 0.6)),
    ];
    let client = client_for(scripted);
    let got = fluent_llm::client::block_on(scope_via_match(
        &client,
        "where does tournament silence resolve",
        &["scope".to_string()],
        &tournament_crates(),
        None,
    ));
    assert_eq!(got, None);
}
