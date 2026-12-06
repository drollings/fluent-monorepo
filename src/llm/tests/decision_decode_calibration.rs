//! Two-axis calibration harness for partial-coverage logprob decoding.
//!
//! The `DecodePolicy` floor is a producer-confidence heuristic: it earns
//! the right to emit non-degraded, cacheable decisions only through a
//! task-value sweep (positives vs. a must-not-fire control group) gated by
//! `gate_for_point_with`. No floor is trusted by assertion.

use fluent_llm::decision::{
    CaseProvenance, DecodePolicy, GateParams, ScoredCase, allowed_token_mass,
    decode_choice_with_policy,
};

fn provenance() -> CaseProvenance {
    CaseProvenance::human("decode-calibration", "2026-12-06")
}

fn entry(token: &str, p: f64) -> serde_json::Value {
    serde_json::json!({ "token": token, "logprob": p.ln() })
}

fn response(content: &str, reasoning: &str, tops: &[serde_json::Value]) -> serde_json::Value {
    serde_json::json!({
        "choices": [{
            "message": {"role": "assistant", "content": content, "reasoning_content": reasoning},
            "logprobs": {"content": [{
                "token": content, "logprob": -0.01,
                "top_logprobs": tops,
            }]},
        }],
    })
}

fn candidates(list: &[&str]) -> Vec<String> {
    list.iter().map(ToString::to_string).collect()
}

struct CorpusCase {
    name: &'static str,
    body: serde_json::Value,
    options: Vec<String>,
    /// Expected winner when the policy admits (`None` = must never admit
    /// non-degraded).
    expected: Option<&'static str>,
    control: bool,
}

fn positives() -> Vec<CorpusCase> {
    // Six ballots where the true winner carries >= 0.95 mass; tokenizer
    // variants (" A") crowd low-probability losers out of the top entries.
    let mut cases = Vec::new();
    let winners = ["A", "B", "C", "D", "E", "F"];
    for (i, winner) in winners.iter().enumerate() {
        let loser = if *winner == "A" { "B" } else { "A" };
        let tops = vec![
            entry(winner, 0.90),
            entry(&format!(" {winner}"), 0.06),
            entry(loser, 0.02),
            entry(" the", 0.01),
            entry("ing", 0.005),
        ];
        cases.push(CorpusCase {
            name: Box::leak(format!("positive-{i}").into_boxed_str()),
            body: response(winner, "", &tops),
            options: candidates(&["A", "B", "C", "D", "E", "F"]),
            expected: Some(winner),
            control: false,
        });
    }
    cases
}

fn controls() -> Vec<CorpusCase> {
    let mut cases = Vec::new();
    // (a) Thin tail: one candidate at p <= 0.10 while prose holds 0.90.
    let mut thin = vec![entry("A", 0.08)];
    for i in 0..9 {
        thin.push(entry(&format!("w{i}"), 0.09));
    }
    cases.push(CorpusCase {
        name: "control-thin-tail",
        body: response("A", "", &thin),
        options: candidates(&["A", "B", "C"]),
        expected: None,
        control: true,
    });
    // (b) Near tie: the residual unseen mass could outrank the seen
    // winner (winner 0.30 <= residual 0.50), so admission is unprovable.
    cases.push(CorpusCase {
        name: "control-near-tie",
        body: response(
            "A",
            "",
            &[entry("A", 0.30), entry("B", 0.10), entry("prose", 0.10)],
        ),
        options: candidates(&["A", "B", "C", "D", "E", "F", "G", "H", "I", "J"]),
        expected: None,
        control: true,
    });
    // (c) Reasoning hijack: the token went to reasoning_content.
    cases.push(CorpusCase {
        name: "control-hijack",
        body: response("", "thinking about A", &[]),
        options: candidates(&["A", "B"]),
        expected: None,
        control: true,
    });
    cases
}

fn mass_of(case: &CorpusCase) -> f64 {
    let tops = case
        .body
        .get("choices")
        .and_then(|c| c.as_array())
        .and_then(|a| a.first())
        .and_then(|c| c.get("logprobs"))
        .and_then(|l| l.get("content"))
        .and_then(|c| c.as_array())
        .and_then(|a| a.first())
        .and_then(|e| e.get("top_logprobs"))
        .and_then(|t| t.as_array())
        .cloned()
        .unwrap_or_default();
    let refs: Vec<&str> = case.options.iter().map(String::as_str).collect();
    allowed_token_mass(&tops, &refs).unwrap_or(0.0)
}

fn scored(corpus: &[CorpusCase]) -> Vec<ScoredCase> {
    corpus
        .iter()
        .map(|case| ScoredCase {
            score: mass_of(case),
            expected: !case.control,
            control: case.control,
            provenance: provenance(),
        })
        .collect()
}

#[test]
fn sweep_promotes_a_floor_with_zero_control_fires() {
    let mut corpus = positives();
    corpus.extend(controls());
    let cases = scored(&corpus);
    let params = GateParams {
        min_precision: 0.90,
        max_fpr: 0.05,
        min_recall: 0.0,
        max_control_fires: 0,
        min_positive_support: 1,
        min_true_positives: 1,
    };
    // A permissive floor lets the thin tail through: the gate refuses.
    assert!(
        !fluent_llm::decision::gate_for_point_with(&cases, 0.05, &params),
        "thin-tail control must fire below the band"
    );
    // Sweep the candidate band and require a passing floor.
    let floors: Vec<f64> = (50..=99).map(|i| f64::from(i) / 100.0).collect();
    let swept = common_core::calibration::sweep_thresholds(
        &cases,
        |c: &ScoredCase| c.score,
        |c: &ScoredCase| c.expected,
        &floors,
    );
    let passing: Vec<f64> = swept
        .iter()
        .filter(|(t, _)| fluent_llm::decision::gate_for_point_with(&cases, *t, &params))
        .map(|(t, _)| *t)
        .collect();
    assert!(
        !passing.is_empty(),
        "sweep must admit a floor separating positives from controls"
    );
    assert!(
        passing.iter().all(|t| *t > 0.40),
        "no passing floor may admit the near-tie mass band: {passing:?}"
    );
    // Promote 0.90: inside the passing band with strong evidence.
    assert!(
        fluent_llm::decision::gate_for_point_with(&cases, 0.90, &params),
        "floor 0.90 must gate clean"
    );
}

#[test]
fn promoted_floor_admits_positives_and_refuses_controls() {
    let policy = DecodePolicy::with_allowed_token_mass(0.90);
    for case in positives() {
        let refs: Vec<&str> = case.options.iter().map(String::as_str).collect();
        let out = decode_choice_with_policy(&case.body, &refs, "m", 1, policy)
            .unwrap_or_else(|e| panic!("positive {} must decode: {e:?}", case.name));
        assert!(!out.degraded, "positive {} is measured", case.name);
        assert_eq!(out.label, case.expected.unwrap(), "{}", case.name);
    }
    for case in controls() {
        let refs: Vec<&str> = case.options.iter().map(String::as_str).collect();
        let admitted =
            decode_choice_with_policy(&case.body, &refs, "m", 1, policy).is_ok_and(|d| !d.degraded);
        assert!(!admitted, "control {} must never admit", case.name);
    }
}

#[test]
fn residual_check_rejects_unprovable_winners_below_the_floor() {
    // The near-tie control carries 0.40 ballot mass: a floor of 0.30 would
    // admit it on mass alone, but the residual check refuses because the
    // unseen 0.50 could outrank the 0.30 seen winner.
    let near_tie = controls()
        .into_iter()
        .find(|c| c.name == "control-near-tie")
        .unwrap();
    let refs: Vec<&str> = near_tie.options.iter().map(String::as_str).collect();
    let policy = DecodePolicy::with_allowed_token_mass(0.30);
    let admitted =
        decode_choice_with_policy(&near_tie.body, &refs, "m", 1, policy).is_ok_and(|d| !d.degraded);
    assert!(!admitted, "unprovable winner refused despite mass >= floor");
}

#[test]
fn strict_default_still_requires_all_candidates_seen() {
    // Byte-identical default: a strong partial majority (0.96 on A, C
    // unseen) falls back instead of admitting non-degraded.
    let positive = &positives()[0];
    let refs: Vec<&str> = positive.options.iter().map(String::as_str).collect();
    let out = fluent_llm::decision::decode_choice(&positive.body, &refs, "m", 1)
        .expect("strict falls back to text");
    assert!(out.degraded, "strict default degrades partial coverage");
}
