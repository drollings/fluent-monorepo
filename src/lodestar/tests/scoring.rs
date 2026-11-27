//! Shadow-scoring contract tests: closed verdict set, strict
//! schema parsing with a fenced fallback rung, transport and schema
//! failures degrading to Unjudged, stub determinism, and prompt
//! goldens. Hermetic: stub runners only, never the network.

use super::scoring::{
    failing_runner, parse_model_response, score_comment, scoring_prompt, stub_runner,
    ClosedVerdict, ScoringOutcome,
};

fn stale_json() -> &'static str {
    r#"{"verdict":"stale","spans":[{"start_line":3,"end_line":5}],"confidence":0.8,"note":"names a removed symbol"}"#
}

#[test]
fn valid_stale_response_parses_with_spans() {
    let score = parse_model_response(stale_json()).expect("valid response parses");
    assert_eq!(score.verdict, ClosedVerdict::Stale);
    assert_eq!(score.spans.len(), 1);
    assert_eq!(score.spans[0].start_line, 3);
    assert_eq!(score.spans[0].end_line, 5);
    assert!((score.confidence - 0.8).abs() < 1e-9);
}

#[test]
fn closed_set_covers_all_three_verdicts() {
    for (raw, expected) in [
        (r#"{"verdict":"stale"}"#, ClosedVerdict::Stale),
        (r#"{"verdict":"ok"}"#, ClosedVerdict::Ok),
        (r#"{"verdict":"verbose"}"#, ClosedVerdict::Verbose),
    ] {
        assert_eq!(
            parse_model_response(raw)
                .expect("closed verdict parses")
                .verdict,
            expected
        );
    }
}

#[test]
fn unknown_verdict_is_rejected() {
    assert!(parse_model_response(r#"{"verdict":"maybe"}"#).is_err());
}

#[test]
fn malformed_json_is_rejected() {
    assert!(parse_model_response("not json at all").is_err());
    assert!(parse_model_response(r#"{"verdict":}"#).is_err());
}

#[test]
fn fenced_block_parses_through_the_fallback_rung() {
    let fenced = format!(
        "Here is the verdict:\n```json\n{stale}\n```",
        stale = stale_json()
    );
    let score = parse_model_response(&fenced).expect("fenced response parses");
    assert_eq!(score.verdict, ClosedVerdict::Stale);
}

#[test]
fn out_of_range_confidence_is_rejected() {
    assert!(parse_model_response(r#"{"verdict":"ok","confidence":1.5}"#).is_err());
    assert!(parse_model_response(r#"{"verdict":"ok","confidence":-0.1}"#).is_err());
}

#[test]
fn inverted_spans_are_rejected() {
    let raw = r#"{"verdict":"stale","spans":[{"start_line":9,"end_line":4}]}"#;
    assert!(parse_model_response(raw).is_err());
}

#[test]
fn transport_failure_degrades_to_unjudged() {
    let outcome = score_comment("Loads the file.", &failing_runner("dial refused"));
    match outcome {
        ScoringOutcome::Unjudged(reason) => assert!(reason.contains("dial refused")),
        ScoringOutcome::Scored(_) => panic!("transport failure must not score"),
    }
}

#[test]
fn schema_failure_degrades_to_unjudged() {
    let outcome = score_comment("Loads the file.", &stub_runner("garbage"));
    assert!(matches!(outcome, ScoringOutcome::Unjudged(_)));
}

#[test]
fn stub_scores_end_to_end_and_stays_deterministic() {
    let runner = stub_runner(stale_json());
    let first = score_comment("Calls `gone`.", &runner);
    let second = score_comment("Calls `gone`.", &runner);
    assert_eq!(first, second);
    match first {
        ScoringOutcome::Scored(score) => assert_eq!(score.verdict, ClosedVerdict::Stale),
        ScoringOutcome::Unjudged(reason) => panic!("stub must score: {reason}"),
    }
}

#[test]
fn prompt_carries_the_doc_and_the_closed_set() {
    let prompt = scoring_prompt("Calls `gone`.");
    assert!(prompt.contains("Calls `gone`."));
    assert!(prompt.contains("stale") && prompt.contains("ok") && prompt.contains("verbose"));
}

#[test]
fn contextual_prompt_names_criteria_and_known_symbols() {
    let prompt = super::scoring::scoring_prompt_with_context(
        "Calls `gone`.",
        &["here".to_string(), "gone".to_string()],
    );
    assert!(prompt.contains("Calls `gone`."));
    assert!(prompt.contains("here") && prompt.contains("gone"));
    assert!(prompt.contains("stale") && prompt.contains("ok") && prompt.contains("verbose"));
    assert!(
        prompt.contains("template placeholder") || prompt.contains("placeholder"),
        "criteria name what counts as stale: {prompt}"
    );
}
