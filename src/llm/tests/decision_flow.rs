//! M7.1 characterization for the flow primitives (`semantic_if`,
//! `match_arm`, `rerank_items`, `descend_tree`): fail-closed
//! defaults, empty/single options, threshold edges, error paths —
//! no call-site specifics. Hermetic: `ScriptedDecideBackend`, no
//! endpoint.

use std::sync::Arc;

use fluent_llm::client::{LlmClient, block_on};
use fluent_llm::decision::{
    Decision, DecisionError, FlowAsk, RerankItem, ScriptedDecideBackend, TreeLevel, descend_tree,
    match_arm, rerank_items, semantic_if,
};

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
    LlmClient::deciding(
        "http://127.0.0.1:9",
        "stub",
        Arc::new(ScriptedDecideBackend::new(script)),
    )
}

#[test]
fn deciding_pairs_model_with_backend_atomically() {
    // The constructor is the single home for model+backend pairing:
    // the rendered request must carry the constructor's model.
    let backend = Arc::new(ScriptedDecideBackend::canned(choice("yes", 0.9)));
    let probe = Arc::clone(&backend);
    let client = LlmClient::deciding("http://127.0.0.1:9", "paired", backend);
    assert!(block_on(semantic_if(
        &client,
        "st",
        "q?",
        &FlowAsk::ask(0.5),
        false
    )));
    let requests = probe.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(requests[0].model, "paired", "{requests:?}");
}

#[test]
fn semantic_if_acts_on_gated_yes() {
    let ask = FlowAsk::ask(0.5);
    assert!(block_on(semantic_if(
        &client(vec![Ok(choice("yes", 0.9))]),
        "st",
        "q?",
        &ask,
        false
    )));
    assert!(!block_on(semantic_if(
        &client(vec![Ok(choice("no", 0.9))]),
        "st",
        "q?",
        &ask,
        false
    )));
}

#[test]
fn semantic_if_below_gate_is_not_yes() {
    let ask = FlowAsk::ask(0.5);
    // Below-gate "yes": top-1 mass sits under the act bar, so the
    // label alone must not act. (Built directly: the `choice`
    // helper always makes its label top-1.)
    let weak_yes = Decision::from_distribution(
        "yes",
        vec![
            ("yes".to_string(), 0.3),
            ("no".to_string(), 0.35),
            ("other".to_string(), 0.35),
        ],
        "m".into(),
        1,
        0,
        false,
    )
    .expect("canned");
    assert!(!block_on(semantic_if(
        &client(vec![Ok(weak_yes)]),
        "st",
        "q?",
        &ask,
        false
    )));
}

#[test]
fn semantic_if_fails_closed_to_default() {
    let ask = FlowAsk::ask(0.5);
    let err = Err(DecisionError::Unavailable("down".to_string()));
    assert!(block_on(semantic_if(
        &client(vec![err]),
        "st",
        "q?",
        &ask,
        true
    )));
    let err = Err(DecisionError::Unavailable("down".to_string()));
    assert!(!block_on(semantic_if(
        &client(vec![err]),
        "st",
        "q?",
        &ask,
        false
    )));
}

#[test]
fn match_arm_returns_winner_index() {
    let ask = FlowAsk::ask(0.5);
    let arms = vec!["a".to_string(), "b".to_string(), "c".to_string()];
    let (index, decision) = block_on(match_arm(
        &client(vec![Ok(choice("b", 0.8))]),
        "st",
        "q?",
        &arms,
        &ask,
        0,
    ));
    assert_eq!(index, 1);
    assert!(decision.is_some());
}

#[test]
fn match_arm_fails_closed() {
    let ask = FlowAsk::ask(0.5);
    let arms = vec!["a".to_string(), "b".to_string()];
    // An unknown winner label resolves to the default with no decision:
    // the ballot was not won, so nothing is reported as won.
    let (index, decision) = block_on(match_arm(
        &client(vec![Ok(choice("zzz", 0.9))]),
        "st",
        "q?",
        &arms,
        &ask,
        1,
    ));
    assert_eq!(index, 1);
    assert!(decision.is_none());
    let err = Err(DecisionError::Unavailable("down".to_string()));
    let (index, decision) = block_on(match_arm(&client(vec![err]), "st", "q?", &arms, &ask, 1));
    assert_eq!(index, 1);
    assert!(decision.is_none());
    let (index, decision) = block_on(match_arm(
        &client(vec![]),
        "st",
        "q?",
        &["only".to_string()],
        &ask,
        0,
    ));
    assert_eq!(index, 0);
    assert!(decision.is_none());
}

#[test]
fn rerank_items_orders_by_score() {
    let ask = FlowAsk::ask(0.5);
    let items = vec![
        RerankItem {
            id: "low".to_string(),
            text: "cold".to_string(),
        },
        RerankItem {
            id: "high".to_string(),
            text: "hot".to_string(),
        },
    ];
    let order = block_on(rerank_items(
        &client(vec![Ok(score("2", 0.7)), Ok(score("5", 0.8))]),
        "st",
        &items,
        &ask,
    ));
    assert_eq!(order, vec![1, 0]);
    assert!(
        block_on(rerank_items(&client(vec![]), "st", &[], &ask)).is_empty(),
        "expected empty"
    );
    let err = Err(DecisionError::Unavailable("down".to_string()));
    let order = block_on(rerank_items(&client(vec![err]), "st", &items, &ask));
    assert_eq!(order, vec![0, 1]);
}

#[test]
fn descend_tree_settles_at_first_clearing_gate() {
    let ask = FlowAsk::ask(0.5);
    let levels = vec![
        TreeLevel {
            state: "s0".to_string(),
            question: "q0?".to_string(),
            options: vec!["x".to_string(), "y".to_string()],
            act: 0.9,
        },
        TreeLevel {
            state: "s1".to_string(),
            question: "q1?".to_string(),
            options: vec!["p".to_string(), "q".to_string()],
            act: 0.5,
        },
    ];
    let outcome = block_on(descend_tree(
        &client(vec![Ok(choice("x", 0.6)), Ok(choice("q", 0.8))]),
        &ask,
        &levels,
    ));
    assert!(outcome.settled);
    assert_eq!(
        outcome.path,
        vec![(0, "x".to_string()), (1, "q".to_string())]
    );
    assert_eq!(outcome.decision.map(|d| d.label), Some("q".to_string()));
}

#[test]
fn descend_tree_unsettled_when_no_gate_clears() {
    let ask = FlowAsk::ask(0.5);
    let levels = vec![TreeLevel {
        state: "s".to_string(),
        question: "q?".to_string(),
        options: vec!["x".to_string(), "y".to_string()],
        act: 0.99,
    }];
    let outcome = block_on(descend_tree(
        &client(vec![Ok(choice("x", 0.6))]),
        &ask,
        &levels,
    ));
    assert!(!outcome.settled);
    assert!(outcome.decision.is_none());
    assert_eq!(outcome.path, vec![(0, "x".to_string())]);
    assert!(
        block_on(descend_tree(&client(vec![]), &ask, &[]))
            .path
            .is_empty(),
        "expected empty"
    );
}

#[test]
fn default_ask_gates_at_point_eight() {
    // The conservative backstop: winners under 0.8 confidence do not act.
    assert!((FlowAsk::default().act - 0.8).abs() < f64::EPSILON);
}

#[test]
fn match_arm_below_gate_is_default_without_decision() {
    // Same winner the gated test accepts at 0.8, rejected at 0.6:
    // a doubtful winner is not a result, matching semantic_if.
    let strict = FlowAsk::ask(0.8);
    let arms = vec!["a".to_string(), "b".to_string(), "c".to_string()];
    let (index, decision) = block_on(match_arm(
        &client(vec![Ok(choice("b", 0.9))]),
        "st",
        "q?",
        &arms,
        &strict,
        0,
    ));
    assert_eq!(index, 1);
    assert!(decision.is_some());
    let (index, decision) = block_on(match_arm(
        &client(vec![Ok(choice("b", 0.6))]),
        "st",
        "q?",
        &arms,
        &strict,
        0,
    ));
    assert_eq!(index, 0);
    assert!(decision.is_none());
    // Unknown labels below the bar also resolve to no-decision now.
    let (index, decision) = block_on(match_arm(
        &client(vec![Ok(choice("zzz", 0.6))]),
        "st",
        "q?",
        &arms,
        &strict,
        2,
    ));
    assert_eq!(index, 2);
    assert!(decision.is_none());
}

#[test]
fn semantic_if_rejects_degraded_high_mass() {
    let ask = FlowAsk::ask(0.5);
    let mut degraded = choice("yes", 0.95);
    degraded.degraded = true;
    assert!(!block_on(semantic_if(
        &client(vec![Ok(degraded)]),
        "st",
        "q?",
        &ask,
        false
    )));
}

#[test]
fn match_arm_many_delegates_small_sets() {
    use fluent_llm::decision::match_arm_many;
    let ask = FlowAsk::ask(0.5);
    let arms = vec!["a".to_string(), "b".to_string()];
    let (index, decision) = block_on(match_arm_many(
        &client(vec![Ok(choice("b", 0.9))]),
        "st",
        "q?",
        &arms,
        &ask,
        0,
    ));
    assert_eq!(index, 1);
    assert!(decision.is_some());
}

#[test]
fn match_arm_many_tournaments_over_cap() {
    use fluent_llm::decision::match_arm_many;
    let ask = FlowAsk::ask(0.5);
    let arms: Vec<String> = (0..12).map(|i| format!("a{i}")).collect();
    // Round 1: chunk0 winner a1, chunk1 winner a10; final: a1 wins.
    let script = vec![
        Ok(choice("a1", 0.9)),
        Ok(choice("a10", 0.9)),
        Ok(choice("a1", 0.9)),
    ];
    let (index, decision) = block_on(match_arm_many(&client(script), "st", "q?", &arms, &ask, 0));
    assert_eq!(index, 1);
    assert_eq!(decision.expect("winner").label, "a1");
}

#[test]
fn match_arm_reasoned_rejects_unknown_winner() {
    use fluent_llm::decision::{UnaskedReason, match_arm_reasoned};
    let ask = FlowAsk::ask(0.5);
    let arms = vec!["red".to_string(), "blue".to_string()];
    let outcome = block_on(match_arm_reasoned(
        &client(vec![Ok(choice("zzz", 0.9))]),
        "st",
        "pick?",
        &arms,
        &ask,
        7,
    ));
    assert_eq!(outcome.index, 7);
    assert!(
        outcome.decision.is_none(),
        "unknown winner reports no decision"
    );
    assert!(
        matches!(outcome.unasked, Some(UnaskedReason::Invalid(_))),
        "recorded as invalid, got {:?}",
        outcome.unasked
    );
}

#[test]
fn descend_tree_ignores_unknown_winner_without_settling() {
    use fluent_llm::decision::TreeLevel;
    let ask = FlowAsk::ask(0.5);
    let levels = vec![TreeLevel {
        state: "st".to_string(),
        question: "q?".to_string(),
        options: vec!["A".to_string(), "B".to_string()],
        act: 0.5,
    }];
    let outcome = block_on(descend_tree(
        &client(vec![Ok(choice("zzz", 0.9))]),
        &ask,
        &levels,
    ));
    assert!(!outcome.settled, "unknown winner never settles");
    assert!(outcome.decision.is_none());
    assert!(
        outcome.path.is_empty(),
        "no phantom path entry: {:?}",
        outcome.path
    );
}

#[test]
fn match_arm_many_off_ballot_returns_default_without_decision() {
    // Over-cap tournament whose final winner names no offered arm:
    // fail closed on (default, None), matching match_arm_reasoned —
    // never a phantom index paired with the undecided distribution.
    use fluent_llm::decision::match_arm_many;
    let ask = FlowAsk::ask(0.5);
    let arms: Vec<String> = (0..12).map(|i| format!("a{i}")).collect();
    let script = vec![
        Ok(choice("a1", 0.9)),
        Ok(choice("a10", 0.9)),
        Ok(choice("zzz", 0.9)),
    ];
    let (index, decision) = block_on(match_arm_many(&client(script), "st", "q?", &arms, &ask, 4));
    assert_eq!(index, 4);
    assert!(decision.is_none(), "off-ballot winner settles nothing");
}

#[test]
fn single_question_helpers_need_no_pool_shutdown() {
    // The single-question fast path calls client.decide_async directly:
    // no DecidePool is built, so there is nothing to shut down.
    // This test pins the call shape — it compiles only because the
    // helpers take &LlmClient with no pool argument.
    use fluent_llm::decision::match_arm_reasoned;
    let ask = FlowAsk::ask(0.5);
    let arms = vec!["a".to_string(), "b".to_string()];
    let outcome = block_on(match_arm_reasoned(
        &client(vec![Ok(choice("a", 0.9))]),
        "st",
        "q?",
        &arms,
        &ask,
        0,
    ));
    assert_eq!(outcome.index, 0);
    assert!(outcome.decision.is_some());
    assert!(block_on(semantic_if(
        &client(vec![Ok(choice("yes", 0.9))]),
        "st",
        "q?",
        &ask,
        false
    )));
}
