//! Native doc judge: choice labels, batch alignment, fail-closed
//! transport behavior. Included via `#[path]` forwarder from
//! `read/decide.rs`, per repo convention. Hermetic: scripted
//! `DecideBackend`, no endpoint.

use super::*;
use fluent_llm::decision::{Decision, DecisionError, ScriptedDecideBackend};

fn strong(label: &str) -> Decision {
    Decision::from_distribution(
        label,
        vec![("strong".to_string(), 0.9), ("considered".to_string(), 0.1)],
        "decision".to_string(),
        1,
        3,
        false,
    )
    .expect("decision")
}

#[test]
fn judge_maps_labels_and_confidence() {
    let backend = ScriptedDecideBackend::new(vec![Ok(strong("strong")), Ok(strong("considered"))]);
    let judge = DocJudge::new(
        &backend,
        "decision".to_string(),
        std::time::Duration::from_secs(2),
    );
    let verdicts = judge.judge(
        "how does sync work",
        &[
            (
                "doc/a.md#one".to_string(),
                "Sync converges mirrors.".to_string(),
            ),
            ("doc/b.md#two".to_string(), "Unrelated baking.".to_string()),
        ],
    );
    assert_eq!(verdicts.len(), 2, "{verdicts:?}");
    assert_eq!(verdicts[0].label, DocLabel::Strong);
    assert_eq!(verdicts[1].label, DocLabel::Considered);
    assert!(verdicts[0].confidence > 0.0);
    // One batched multi-question POST, not N round trips: sequential
    // per-question calls would serialize latency per candidate.
    assert_eq!(
        backend.requests().len(),
        2,
        "one request per candidate: {:?}",
        backend.requests().len()
    );
    for request in backend.requests() {
        assert_eq!(request.kind, fluent_llm::decision::DecisionKind::Choice);
        assert!(!request.state.is_empty(), "state carries query + excerpts");
        assert_eq!(request.options.len(), 2);
    }
}

#[test]
fn transport_failure_fails_closed_to_considered() {
    let backend = ScriptedDecideBackend::new(vec![Err(DecisionError::Unavailable(
        "transport down".to_string(),
    ))]);
    let judge = DocJudge::new(
        &backend,
        "decision".to_string(),
        std::time::Duration::from_secs(2),
    );
    let verdicts = judge.judge(
        "how does sync work",
        &[(
            "doc/a.md#one".to_string(),
            "Sync converges mirrors.".to_string(),
        )],
    );
    assert_eq!(verdicts.len(), 1);
    assert_eq!(verdicts[0].label, DocLabel::Considered);
    assert!(verdicts[0].confidence.abs() < f64::EPSILON);
}

#[test]
fn empty_candidates_make_no_calls() {
    let backend = ScriptedDecideBackend::new(vec![]);
    let judge = DocJudge::new(
        &backend,
        "decision".to_string(),
        std::time::Duration::from_secs(2),
    );
    assert!(judge.judge("q", &[]).is_empty(), "expected empty");
    assert!(backend.requests().is_empty(), "expected empty");
}

/// M4.1 characterization: closed-enum label parsing (C10) — case
/// folding, surrounding whitespace, unknown → fail-closed default.
/// Pinned before migrating `from_label` bodies to `match_label`.
#[test]
fn from_label_edge_table() {
    use super::{CandidateLabel, DocLabel, FindingLabel, SupportLabel};
    assert_eq!(DocLabel::from_label("STRONG"), DocLabel::Strong);
    assert_eq!(DocLabel::from_label(" strong "), DocLabel::Strong);
    assert_eq!(DocLabel::from_label("weak"), DocLabel::Considered);
    assert_eq!(DocLabel::from_label(""), DocLabel::Considered);
    assert_eq!(FindingLabel::from_label("RELEVANT"), FindingLabel::Relevant);
    assert_eq!(
        FindingLabel::from_label("  irrelevant\n"),
        FindingLabel::Irrelevant
    );
    assert_eq!(
        FindingLabel::from_label("maybe"),
        FindingLabel::Insufficient
    );
    assert_eq!(
        SupportLabel::from_label("SUPPORTED"),
        SupportLabel::Supported
    );
    assert_eq!(
        SupportLabel::from_label("contradicted"),
        SupportLabel::Contradicted
    );
    assert_eq!(SupportLabel::from_label("nope"), SupportLabel::Insufficient);
}

#[test]
fn flow_match_arm_agrees_with_judge_on_confident_verdicts() {
    // M7 shadow-dogfood parity harness (no production change): the same
    // scripted backend drives the hand-rolled judge and the flow
    // equivalent built through `LlmClient::deciding`. Agreement on
    // confident verdicts proves flow can express the judge; the
    // below-gate divergence is asserted explicitly below, since the
    // judge reports raw confidence for downstream gating while flow
    // abstains inline — a migration must pick exactly one owner.
    use fluent_llm::client::{LlmClient, block_on};
    use fluent_llm::decision::{FlowAsk, PromptPack, match_arm};
    use std::sync::Arc;

    let pack = PromptPack::new(
        "doc-judge".to_string(),
        1,
        "choice".to_string(),
        DocLabel::prompt(0),
        "strong,considered".to_string(),
    );
    let backend: Arc<dyn fluent_llm::decision::DecideBackend> =
        Arc::new(ScriptedDecideBackend::new(vec![
            Ok(strong("strong")),
            Ok(strong("strong")),
        ]));
    let judge = DocJudge::new(
        &*backend,
        "decision".to_string(),
        std::time::Duration::from_secs(2),
    );
    let client = LlmClient::deciding("http://127.0.0.1:9", "decision", Arc::clone(&backend));
    let query = "how does sync work";
    let id = "doc/a.md#one".to_string();
    let excerpt = "Sync converges mirrors.".to_string();

    let verdicts = judge.judge(query, &[(id.clone(), excerpt.clone())]);
    assert_eq!(verdicts.len(), 1, "{verdicts:?}");
    assert_eq!(verdicts[0].label, DocLabel::Strong);

    let mut state = format!("Query: {query}\n");
    state.push_str(&DocLabel::state_line(0, &id, &excerpt));
    let arms = vec!["strong".to_string(), "considered".to_string()];
    let ask = FlowAsk::ask_packed(0.8, pack);
    let (index, decision) = block_on(match_arm(
        &client,
        &state,
        &DocLabel::question(0, &id),
        &arms,
        &ask,
        1,
    ));
    assert_eq!(index, 0, "flow picks the same winner");
    assert_eq!(
        decision.expect("flow decision").label,
        "strong",
        "same label, same confidence axis"
    );
}

#[test]
fn flow_abstains_where_judge_reports_raw_confidence() {
    // Documented divergence, not a failure: at 0.6 the judge still
    // reports `Strong` with confidence 0.6 (downstream gates on it),
    // while flow resolves to `(default, None)`. A migration must move
    // the gate, never duplicate it — both owners firing would
    // double-filter, neither would pass everything through.
    use fluent_llm::client::{LlmClient, block_on};
    use fluent_llm::decision::{FlowAsk, PromptPack, match_arm};
    use std::sync::Arc;

    let weak = Decision::from_distribution(
        "strong",
        vec![("strong".to_string(), 0.6), ("considered".to_string(), 0.4)],
        "decision".to_string(),
        1,
        3,
        false,
    )
    .expect("decision");
    let pack = PromptPack::new(
        "doc-judge".to_string(),
        1,
        "choice".to_string(),
        DocLabel::prompt(0),
        "strong,considered".to_string(),
    );
    let backend: Arc<dyn fluent_llm::decision::DecideBackend> =
        Arc::new(ScriptedDecideBackend::new(vec![Ok(weak)]));
    let judge = DocJudge::new(
        &*backend,
        "decision".to_string(),
        std::time::Duration::from_secs(2),
    );
    let client = LlmClient::deciding("http://127.0.0.1:9", "decision", Arc::clone(&backend));
    let verdicts = judge.judge(
        "how does sync work",
        &[("doc/a.md#one".to_string(), "Sync converges.".to_string())],
    );
    assert_eq!(verdicts[0].label, DocLabel::Strong);
    assert!(verdicts[0].confidence < 0.8);

    let ask = FlowAsk::ask_packed(0.8, pack);
    let arms = vec!["strong".to_string(), "considered".to_string()];
    let (index, decision) = block_on(match_arm(&client, "st", "q?", &arms, &ask, 1));
    assert_eq!(index, 1, "below-gate resolves to default");
    assert!(decision.is_none(), "no decision below the bar");
}
