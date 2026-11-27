//! Shadow-scoring contract tests: closed verdict set, strict
//! schema parsing with a fenced fallback rung, transport and schema
//! failures degrading to Unjudged, stub determinism, and prompt
//! goldens. Hermetic: stub runners only, never the network.

use super::scoring::{
    ClosedVerdict, ScoringOutcome, failing_runner, parse_model_response, score_comment,
    scoring_prompt, stub_runner,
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

fn numbered_lines(count: usize) -> String {
    (1..=count)
        .map(|n| format!("line {n} of code"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn code_excerpt_windows_signature_plus_three() {
    let text = numbered_lines(20);
    let excerpt = super::scoring::code_excerpt("a.rs", &text, 10, 14);
    assert!(
        excerpt.contains("--- a.rs:7-17 ---"),
        "header names the span: {excerpt}"
    );
    assert!(
        excerpt.contains("line 10 of code"),
        "signature line present: {excerpt}"
    );
    assert!(
        excerpt.contains("line 7 of code"),
        "three lines before: {excerpt}"
    );
    assert!(
        excerpt.contains("line 17 of code"),
        "three lines after: {excerpt}"
    );
    assert!(
        !excerpt.contains("line 6 of code"),
        "window cuts above: {excerpt}"
    );
    assert!(
        !excerpt.contains("line 18 of code"),
        "window cuts below: {excerpt}"
    );
    assert!(
        excerpt.contains("```code"),
        "excerpts ride inert fences: {excerpt}"
    );
}

#[test]
fn code_excerpt_clamps_at_file_edges() {
    let text = numbered_lines(5);
    let head = super::scoring::code_excerpt("a.rs", &text, 1, 2);
    assert!(head.contains("line 1 of code") && head.contains("line 5 of code"));
    let tail = super::scoring::code_excerpt("a.rs", &text, 5, 5);
    assert!(tail.contains("line 2 of code") && tail.contains("line 5 of code"));
    assert!(super::scoring::code_excerpt("a.rs", &text, 9, 99).is_empty());
    assert!(super::scoring::code_excerpt("a.rs", "", 1, 1).is_empty());
}

#[test]
fn code_excerpt_caps_long_spans() {
    let text = numbered_lines(100);
    let excerpt = super::scoring::code_excerpt("a.rs", &text, 50, 90);
    let body_lines = excerpt
        .lines()
        .filter(|line| line.starts_with("line "))
        .count();
    assert!(
        body_lines <= super::scoring::EXCERPT_MAX_LINES,
        "long spans cap at {} lines, got {body_lines}",
        super::scoring::EXCERPT_MAX_LINES
    );
    assert!(
        excerpt.contains("truncated"),
        "cap is loud, never silent: {excerpt}"
    );
    assert!(excerpt.len() <= super::scoring::EXCERPT_MAX_CHARS + 256);
}

#[test]
fn v2_prompt_carries_fenced_excerpts_and_version() {
    let excerpts = vec![super::scoring::code_excerpt(
        "auth.rs",
        &numbered_lines(20),
        10,
        14,
    )];
    let prompt = super::scoring::scoring_prompt_with_context_and_code(
        "Seals the credential.",
        &["seal_credential".to_string()],
        &excerpts,
    );
    assert!(prompt.contains("Seals the credential."));
    assert!(prompt.contains("seal_credential"));
    assert!(prompt.contains("```code"), "excerpts stay fenced: {prompt}");
    assert!(
        prompt.contains("shape v2"),
        "shape version rides the bytes: {prompt}"
    );
}

#[test]
fn v1_prompt_bytes_stay_frozen_without_excerpts() {
    let plain = super::scoring::scoring_prompt_with_context(
        "Seals the credential.",
        &["seal_credential".to_string()],
    );
    let companion = super::scoring::scoring_prompt_with_context_and_code(
        "Seals the credential.",
        &["seal_credential".to_string()],
        &[],
    );
    assert_eq!(
        plain, companion,
        "no excerpts means v1 bytes, never a reshaped prompt"
    );
    assert!(!plain.contains("shape v"), "v1 carries no version marker");
}

#[test]
fn companion_routes_v2_prompt_to_runner() {
    let excerpts = vec![super::scoring::code_excerpt(
        "auth.rs",
        &numbered_lines(20),
        10,
        14,
    )];
    let seen: std::sync::Arc<std::sync::Mutex<Vec<String>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let probe = seen.clone();
    let runner: super::scoring::ScoreRunner = std::sync::Arc::new(move |prompt: &str| {
        probe.lock().expect("lock").push(prompt.to_string());
        Ok(r#"{"verdict":"stale","confidence":0.9,"note":"sig moved"}"#.to_string())
    });
    let outcome = super::scoring::score_comment_with_context_and_code(
        "Seals the credential.",
        &["seal_credential".to_string()],
        &excerpts,
        &runner,
    );
    match outcome {
        super::scoring::ScoringOutcome::Scored(score) => {
            assert_eq!(score.verdict, super::scoring::ClosedVerdict::Stale);
        }
        super::scoring::ScoringOutcome::Unjudged(reason) => panic!("stub must score: {reason}"),
    }
    let prompts = seen.lock().expect("lock");
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].contains("```code"), "runner saw the v2 prompt");
}

#[test]
fn interface_hash_for_matches_sync_receipt_hashes() {
    let kinds = [
        (crate::extract::SymbolKind::Function, "function"),
        (crate::extract::SymbolKind::Class, "class"),
        (crate::extract::SymbolKind::Method, "method"),
        (crate::extract::SymbolKind::Module, "module"),
        (crate::extract::SymbolKind::Constant, "constant"),
        (crate::extract::SymbolKind::Section, "section"),
    ];
    for (kind, spelling) in kinds {
        assert_eq!(
            super::sync::interface_hash(kind, "alpha", 3, 9),
            super::sync::interface_hash_for(spelling, "alpha", 3, 9).expect("known kind hashes"),
            "one hash home, two spellings of the call"
        );
    }
    assert!(super::sync::interface_hash_for("bogus", "alpha", 3, 9).is_none());
}

#[tokio::test]
async fn recorded_receipts_roundtrip_through_sync() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("a.rs"),
        "/// Loads the file.\nfn alpha() {}\n",
    )
    .expect("write");
    let rt = fluent_concurrency::tokio_runtime();
    let caps = fluent_wvr::CapabilitySet::new();
    let state = dir.path().join("state");
    super::sync::run_sync(dir.path(), &state, rt, &caps)
        .await
        .expect("sync");
    let rows = super::sync::recorded_receipts(&state, "a.rs", "alpha");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0.len(), 64, "interface hash recorded");
    assert!(rows[0].1.as_ref().is_some_and(|hash| hash.len() == 64));
    assert!(super::sync::recorded_receipts(&state, "a.rs", "missing").is_empty());
    assert!(super::sync::recorded_receipts(&dir.path().join("nope"), "a.rs", "alpha").is_empty());
}

fn canned_decision(label: &str, confidence: f64) -> super::scoring::DecideFn {
    let label = label.to_string();
    std::sync::Arc::new(move |_: &str, _: &str, _: &[(String, String)]| {
        Ok((label.clone(), confidence))
    })
}

#[test]
fn decision_state_carries_excerpts_and_shape() {
    let excerpts = vec![super::scoring::code_excerpt(
        "a.rs",
        &numbered_lines(20),
        10,
        14,
    )];
    let state = super::scoring::decision_state(
        "Seals the credential.",
        &["seal_credential".to_string()],
        &excerpts,
    );
    assert!(state.contains("Seals the credential."));
    assert!(state.contains("seal_credential"));
    assert!(state.contains("```code"), "excerpts stay fenced: {state}");
    assert!(state.contains("shape v2"), "shape rides the bytes: {state}");
    let bare = super::scoring::decision_state(
        "Seals the credential.",
        &["seal_credential".to_string()],
        &[],
    );
    assert!(bare.contains("Seals the credential."));
    assert!(
        !bare.contains("shape v"),
        "excerpt-free states carry no marker"
    );
}

#[test]
fn decision_companion_maps_labels_to_verdicts() {
    for (label, expected) in [
        ("stale", super::scoring::ClosedVerdict::Stale),
        ("ok", super::scoring::ClosedVerdict::Ok),
        ("verbose", super::scoring::ClosedVerdict::Verbose),
    ] {
        match super::scoring::score_comment_with_decision(
            "Seals the credential.",
            &["seal_credential".to_string()],
            &[],
            &canned_decision(label, 0.9),
        ) {
            super::scoring::ScoringOutcome::Scored(score) => {
                assert_eq!(score.verdict, expected);
                assert!((score.confidence - 0.9).abs() < 1e-9);
                assert!(
                    score.spans.is_empty(),
                    "single-token judgments cite no lines"
                );
            }
            super::scoring::ScoringOutcome::Unjudged(reason) => {
                panic!("canned {label} must score: {reason}")
            }
        }
    }
}

#[test]
fn decision_unknown_label_or_fault_degrades_to_unjudged() {
    let outcome = super::scoring::score_comment_with_decision(
        "Seals the credential.",
        &["seal_credential".to_string()],
        &[],
        &canned_decision("maybe", 0.9),
    );
    assert!(matches!(
        outcome,
        super::scoring::ScoringOutcome::Unjudged(_)
    ));
    let faulty: super::scoring::DecideFn =
        std::sync::Arc::new(|_: &str, _: &str, _: &[(String, String)]| {
            Err("dial refused".to_string())
        });
    let outcome = super::scoring::score_comment_with_decision(
        "Seals the credential.",
        &["seal_credential".to_string()],
        &[],
        &faulty,
    );
    match outcome {
        super::scoring::ScoringOutcome::Unjudged(reason) => {
            assert!(reason.contains("dial refused"));
        }
        super::scoring::ScoringOutcome::Scored(_) => panic!("fault must not score"),
    }
    let overconfident = canned_decision("ok", 1.5);
    let outcome = super::scoring::score_comment_with_decision(
        "Seals the credential.",
        &["seal_credential".to_string()],
        &[],
        &overconfident,
    );
    assert!(matches!(
        outcome,
        super::scoring::ScoringOutcome::Unjudged(_)
    ));
}

#[test]
fn rotation_is_deterministic_and_doc_salted() {
    let options = || {
        vec![
            ("stale".to_string(), "s".to_string()),
            ("ok".to_string(), "o".to_string()),
            ("verbose".to_string(), "v".to_string()),
        ]
    };
    let first = super::scoring::rotate_options_for("Seals the credential.", options());
    assert_eq!(
        first,
        super::scoring::rotate_options_for("Seals the credential.", options())
    );
    let mut sorted = first.clone();
    sorted.sort_unstable();
    let mut want = options();
    want.sort_unstable();
    assert_eq!(sorted, want, "rotation permutes pairs, never drops");
    assert!(
        first.iter().all(|(label, desc)| desc == &label[..1]),
        "pairs stay together: {first:?}"
    );
    let mut seen = std::collections::BTreeSet::new();
    for doc in ["a", "b", "c", "d", "e", "f", "g", "h"] {
        seen.insert(
            super::scoring::rotate_options_for(doc, options())
                .into_iter()
                .map(|(label, _)| label)
                .collect::<Vec<_>>()
                .join(","),
        );
    }
    assert!(
        seen.len() > 1,
        "the salt spreads orders across docs: {seen:?}"
    );
    assert!(super::scoring::rotate_options_for("x", Vec::new()).is_empty());
}

#[test]
fn decision_criteria_carry_the_shared_standard_once_each() {
    let criteria = super::scoring::decision_criteria();
    assert_eq!(criteria.len(), 3);
    let labels: Vec<&str> = criteria.iter().map(|(label, _)| label.as_str()).collect();
    assert_eq!(labels, vec!["stale", "ok", "verbose"]);
    assert!(criteria.iter().all(|(_, desc)| !desc.trim().is_empty()));
    let stale = &criteria[0].1;
    assert!(stale.contains("cannot do what the comment claims"));
    // The standard lives in the options, not the evidence: the state
    // carries docs and excerpts, never the judging standard.
    let state = super::scoring::decision_state("Seals it.", &["s".to_string()], &[]);
    assert!(!state.contains("cannot do what the comment claims"));
}
