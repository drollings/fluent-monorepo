//! Selection calibration: repeatability probe, agreement tests, and the
//! control group that must not fire.
//!
//! All decisions come from `ScriptedDecideBackend` — no endpoints. The
//! helpers mirror `src/llm/tests/decision_flow.rs` (same constructors,
//! same semantics).

use super::*;
use fluent_llm::client::{block_on, LlmClient};
use fluent_llm::decision::{
    match_arm, DecideBackend, Decision, DecisionError, FlowAsk, ScriptedDecideBackend,
};
use std::sync::Arc;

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
        5,
        false,
    )
    .expect("canned")
}

fn score(expected_top: &str, top_p: f64) -> Decision {
    let rungs = ["1", "2", "3", "4", "5"];
    let rest = (1.0 - top_p) / (rungs.len() - 1) as f64;
    Decision::from_distribution(
        expected_top,
        rungs
            .iter()
            .map(|r| (r.to_string(), if *r == expected_top { top_p } else { rest }))
            .collect(),
        "m".into(),
        1,
        5,
        false,
    )
    .expect("canned")
}

fn client(script: Vec<Result<Decision, DecisionError>>) -> LlmClient {
    let backend: Arc<dyn DecideBackend> = Arc::new(ScriptedDecideBackend::new(script));
    let mut client = LlmClient::new("http://127.0.0.1:9", "stub");
    client.decide_backend = Some(backend);
    client
}

fn tool(name: &str, description: &str, tags: &[&str]) -> ToolDescriptor {
    ToolDescriptor {
        name: name.to_string(),
        description: description.to_string(),
        input_schema: serde_json::json!({"type": "object"}),
        tags: tags.iter().map(ToString::to_string).collect(),
        version: 1,
    }
}

fn ask() -> FlowAsk {
    FlowAsk::ask(0.5)
}

fn library() -> Vec<ToolDescriptor> {
    vec![
        tool(
            "email-sender",
            "compose and dispatch electronic correspondence",
            &["messaging", "delivery"],
        ),
        tool(
            "sms-sender",
            "transmit short text notes to phones",
            &["messaging", "mobile"],
        ),
        tool("calculator", "arithmetic evaluation of sums", &["math"]),
    ]
}

// Failure-mode probe F5: one ungated Choice call over the same shortlist
// disagrees with itself across calls — the same question, asked twice of
// a varying producer, picks different tools. A single call therefore
// cannot certify a tool; it can only spend.
#[test]
fn single_choice_call_varies_across_calls() {
    let arms = vec!["calculator".to_string(), "email-sender".to_string()];
    let client = client(vec![
        Ok(choice("calculator", 0.9)),
        Ok(choice("email-sender", 0.9)),
    ]);
    let (first, _) = block_on(match_arm(&client, "q", "pick", &arms, &ask(), 0));
    let (second, _) = block_on(match_arm(&client, "q", "pick", &arms, &ask(), 0));
    assert_ne!(
        first, second,
        "single ungated calls disagree run to run: {first} vs {second}"
    );
}

#[test]
fn settles_when_descent_and_rerank_agree() {
    // Level 0 (domains messaging/math) settles on messaging; level 1
    // settles on email-sender; rerank confirms email-sender first.
    let script = vec![
        Ok(choice("messaging", 0.9)),
        Ok(choice("email-sender", 0.9)),
        Ok(score("5", 0.9)),
        Ok(score("2", 0.9)),
    ];
    let policy = SelectionPolicy::new(ask());
    let selection = block_on(policy.select(&client(script), "send a message", &library()));
    let selection = selection.expect("agreement settles");
    assert_eq!(selection.descriptor.name, "email-sender");
    assert!(selection.settled);
    assert!(!selection.path.is_empty(), "audit path recorded");
    assert_eq!(selection.path[0].1, "messaging");
}

#[test]
fn disagreement_between_descent_and_rerank_yields_none() {
    // Descent picks email-sender but rerank scores sms-sender first:
    // no agreement, no selection — fall back to recall order.
    let script = vec![
        Ok(choice("messaging", 0.9)),
        Ok(choice("email-sender", 0.9)),
        Ok(score("2", 0.9)),
        Ok(score("5", 0.9)),
    ];
    let policy = SelectionPolicy::new(ask());
    assert!(block_on(policy.select(&client(script), "send a message", &library())).is_none());
}

#[test]
fn transport_failure_yields_none() {
    let script = vec![Err(DecisionError::Unavailable("down".to_string()))];
    let policy = SelectionPolicy::new(ask());
    assert!(block_on(policy.select(&client(script), "send a message", &library())).is_none());
}

#[test]
fn below_gate_decisions_do_not_settle() {
    // 0.4 top mass under a 0.5 act gate on a *valid* label: the producer
    // hesitated, so nothing is certified — this is the control shape for
    // out-of-library queries.
    let hesitant = Decision::from_distribution(
        "messaging",
        vec![
            ("messaging".to_string(), 0.2),
            ("math".to_string(), 0.4),
            ("other".to_string(), 0.4),
        ],
        "m".into(),
        1,
        5,
        false,
    )
    .expect("canned");
    let script = vec![Ok(hesitant)];
    let policy = SelectionPolicy::new(ask());
    assert!(
        block_on(policy.select(&client(script), "quantum banana", &library())).is_none(),
        "low-mass answers must not settle"
    );
}

#[test]
fn single_candidate_needs_no_model() {
    let backend = Arc::new(ScriptedDecideBackend::new(vec![]));
    let mut client = LlmClient::new("http://127.0.0.1:9", "stub");
    client.decide_backend = Some(backend.clone() as Arc<dyn DecideBackend>);
    let policy = SelectionPolicy::new(ask());
    let one = vec![tool("only", "the only tool", &["solo"])];
    let selection = block_on(policy.select(&client, "anything", &one)).expect("settles");
    assert_eq!(selection.descriptor.name, "only");
    assert!(
        backend.requests().is_empty(),
        "single candidate spends no model calls"
    );
}

#[test]
fn empty_candidates_yield_none() {
    let policy = SelectionPolicy::new(ask());
    assert!(block_on(policy.select(&client(vec![]), "anything", &[])).is_none());
}

#[test]
fn over_cap_shortlist_trims_without_error() {
    let mut tools = library();
    for i in 0..10 {
        tools.push(tool(
            &format!("extra-{i}"),
            "filler tool for cap testing",
            &["filler"],
        ));
    }
    assert!(tools.len() > MAX_DECISION_OPTIONS);
    // Consistent answers throughout: settles despite trimming.
    let script = vec![
        Ok(choice("messaging", 0.9)),
        Ok(choice("email-sender", 0.9)),
        Ok(score("5", 0.9)),
        Ok(score("5", 0.9)),
        Ok(score("5", 0.9)),
        Ok(score("5", 0.9)),
        Ok(score("5", 0.9)),
        Ok(score("5", 0.9)),
        Ok(score("5", 0.9)),
        Ok(score("5", 0.9)),
        Ok(score("5", 0.9)),
        Ok(score("5", 0.9)),
    ];
    let policy = SelectionPolicy::new(ask());
    let selection = block_on(policy.select(&client(script), "send a message", &tools));
    assert!(selection.is_some(), "over-cap trims, never errors");
}
