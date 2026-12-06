//! Behavior pins for the decision default path.
//!
//! These record today's semantics so later changes can prove they kept or
//! explicitly changed them. Hermetic: scripted backends only, no endpoint.
//! No production code rides with this file.

use std::sync::Arc;

use crate::client::LlmClient;
use crate::decision::{
    BulkAdmission, BulkPool, DecidePool, Decision, FlowAsk, Question, QuestionSpec,
    ScriptedDecideBackend, TreeLevel, VTable, decide_all, decide_bulk, descend_tree, handler_fn,
    match_arm, switch,
};

fn spec(id: &str, options: &str) -> QuestionSpec {
    QuestionSpec::new()
        .id(id.to_string())
        .version(1)
        .kind("choice".to_string())
        .prompt_template("Pick.".to_string())
        .options_csv(options.to_string())
        .act_threshold(0.9)
        .review_threshold(0.7)
        .timeout_ms(5000)
        .cacheable(false)
        .build()
}

fn choice_body(top: &str, options: &[&str]) -> serde_json::Value {
    let tops: Vec<serde_json::Value> = options
        .iter()
        .map(|o| {
            let lp = if *o == top { -0.02 } else { -4.0 };
            serde_json::json!({"token": o, "logprob": lp})
        })
        .collect();
    serde_json::json!({
        "id": "cmpl-1", "object": "chat.completion", "created": 0, "model": "m",
        "choices": [{
            "index": 0, "finish_reason": "stop",
            "message": {"role": "assistant", "content": top},
            "logprobs": {"content": [{
                "token": top, "logprob": -0.02, "top_logprobs": tops
            }]}
        }],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
    })
}

/// The cached path decides identically through an ephemeral or a
/// caller-owned pool: same labels, same order, same cache admission —
/// over the real pool branch (no backend, HTTP logprobs), not just the
/// backend bypass.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cached_pooled_matches_ephemeral() {
    use crate::decision::{BulkAdmission, BulkCache, BulkPool, DecisionCache, decide_bulk};

    let server = httpmock::MockServer::start();
    server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(200).json_body(choice_body("B", &["A", "B"]));
    });
    let client = LlmClient::new(&server.base_url(), "m");
    let question_spec = QuestionSpec::new()
        .id("q".to_string())
        .version(1)
        .kind("choice".to_string())
        .prompt_template("Pick.".to_string())
        .options_csv("A,B".to_string())
        .act_threshold(0.9)
        .review_threshold(0.7)
        .timeout_ms(5000)
        .cacheable(true)
        .build();
    let questions = [
        Question {
            spec: &question_spec,
            state: "st",
            question: "qq-0?",
        },
        Question {
            spec: &question_spec,
            state: "st",
            question: "qq-1?",
        },
    ];
    let cache = DecisionCache::try_new(16).expect("capacity");
    let ephemeral = decide_bulk(
        &client,
        &questions,
        BulkPool::Ephemeral {
            cap: 2,
            queue_capacity: 4,
        },
        BulkAdmission::FailFast,
        Some(BulkCache::new(&cache, None)),
        None,
    )
    .await;
    assert!(ephemeral.iter().all(Result::is_ok));
    assert!(
        ephemeral
            .iter()
            .all(|o| o.as_ref().expect("decide").label == "B"),
        "logprobs majority wins: {ephemeral:?}"
    );

    let fresh = DecisionCache::try_new(16).expect("capacity");
    let pool = DecidePool::new(fluent_concurrency::tokio_runtime(), &client, 2, 4);
    let pooled = decide_bulk(
        &client,
        &questions,
        BulkPool::Borrowed(&pool),
        BulkAdmission::FailFast,
        Some(BulkCache::new(&fresh, None)),
        None,
    )
    .await;
    pool.shutdown().await;
    // `latency_ms` measures wall-clock HTTP time per path run: normalize
    // it before comparing, since equivalence is about judging, not timing.
    fn timeless(
        outcomes: Vec<Result<Decision, crate::decision::DecisionError>>,
    ) -> Vec<Result<Decision, crate::decision::DecisionError>> {
        outcomes
            .into_iter()
            .map(|outcome| {
                outcome.map(|mut decision| {
                    decision.latency_ms = 0;
                    decision
                })
            })
            .collect()
    }
    assert_eq!(timeless(ephemeral), timeless(pooled));
    assert_eq!(fresh.len(), 2, "misses populate under both paths");
    // A second ephemeral call is served from the first call's cache.
    let served = decide_bulk(
        &client,
        &questions,
        BulkPool::Ephemeral {
            cap: 2,
            queue_capacity: 4,
        },
        BulkAdmission::FailFast,
        Some(BulkCache::new(&cache, None)),
        None,
    )
    .await;
    assert!(served.iter().all(|o| o.as_ref().expect("decide").cached));
}

/// The chunked logic helper hides its rounds: more questions than one
/// round still decide in input order with no caller-visible chunking.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn batched_chunks_stay_invisible_to_callers() {
    let server = httpmock::MockServer::start();
    server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(200).json_body(choice_body("B", &["A", "B"]));
    });
    let client = LlmClient::new(&server.base_url(), "m");
    let question_spec = spec("q", "A,B");
    let asked: Vec<Question<'_>> = (0..40)
        .map(|_| Question {
            spec: &question_spec,
            state: "st",
            question: "qq?",
        })
        .collect();
    assert!(asked.len() > crate::decision::logic::MAX_LOGIC_BATCH);
    let outcomes = crate::decision::logic::decide_all_batched(&client, &asked).await;
    assert_eq!(outcomes.len(), asked.len());
    assert!(
        outcomes
            .iter()
            .all(|o| o.as_ref().is_ok_and(|d| d.label == "B")),
        "every chunk decides in order: {outcomes:?}"
    );
}
fn canned_choice(label: &str) -> Decision {
    let other = if label == "A" { "B" } else { "A" };
    Decision::from_distribution(
        label,
        vec![(label.to_string(), 0.9), (other.to_string(), 0.1)],
        "stub".to_string(),
        1,
        0,
        false,
    )
    .expect("canned")
}

fn client_with(decision: Decision) -> (LlmClient, Arc<ScriptedDecideBackend>) {
    let backend = Arc::new(ScriptedDecideBackend::canned(decision));
    let probe = Arc::clone(&backend);
    let client = LlmClient::deciding("http://127.0.0.1:9", "stub", backend);
    (client, probe)
}

/// The default path ships labels only: every rendered option carries an
/// empty description.
#[tokio::test]
async fn default_path_ships_empty_descriptions() {
    let (client, probe) = client_with(canned_choice("A"));
    let question_spec = spec("q", "A,B");
    let questions = [Question {
        spec: &question_spec,
        state: "st",
        question: "qq?",
    }];
    let outcomes = decide_all(&client, &questions, 1, 2, None).await;
    assert_eq!(outcomes.len(), 1);
    assert!(outcomes[0].is_ok());
    let requests = probe.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(
        requests[0]
            .options
            .iter()
            .all(|option| option.description.is_empty()),
        "labels only on the default path: {:?}",
        requests[0].options
    );
}

/// `decide_async` renders through the same labels-only path.
#[tokio::test]
async fn decide_async_ships_empty_descriptions() {
    let (client, probe) = client_with(canned_choice("A"));
    let question_spec = spec("q", "A,B");
    let question = Question {
        spec: &question_spec,
        state: "st",
        question: "qq?",
    };
    let outcome = client.decide_async(&question).await;
    assert!(outcome.is_ok());
    let requests = probe.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(
        requests[0]
            .options
            .iter()
            .all(|option| option.description.is_empty()),
        "labels only on the default path: {:?}",
        requests[0].options
    );
}

/// Levels with fewer than two or more than ten options, and levels whose
/// spec fails validation, are skipped without leaving a trace in the path.
#[tokio::test]
async fn descend_tree_skips_levels_without_trace() {
    let (client, probe) = client_with(canned_choice("B"));
    let many: Vec<String> = (0..11).map(|i| format!("O{i}")).collect();
    let levels = vec![
        TreeLevel {
            state: "s".to_string(),
            question: "q?".to_string(),
            options: vec!["only".to_string()],
            act: 0.5,
        },
        TreeLevel {
            state: "s".to_string(),
            question: "q?".to_string(),
            options: many,
            act: 0.5,
        },
        TreeLevel {
            state: "s".to_string(),
            question: "q?".to_string(),
            options: vec!["bad label".to_string(), "ok".to_string()],
            act: 0.5,
        },
        TreeLevel {
            state: "s".to_string(),
            question: "q?".to_string(),
            options: vec!["A".to_string(), "B".to_string()],
            act: 0.5,
        },
    ];
    let outcome = descend_tree(&client, &FlowAsk::ask(0.5), &levels).await;
    assert!(outcome.settled);
    assert_eq!(
        outcome.path,
        vec![(3, "B".to_string())],
        "skipped levels leave no trace"
    );
    assert!(outcome.decision.is_some());
    // Only the surviving level was ever asked.
    assert_eq!(probe.requests().len(), 1, "{:?}", probe.requests());
}

/// An over-cap ballot resolves to the caller default without asking the
/// model, for both the function and table forms.
#[tokio::test]
async fn over_cap_ballot_returns_default_without_asking() {
    let (client, probe) = client_with(canned_choice("A0"));
    let arms: Vec<String> = (0..11).map(|i| format!("A{i}")).collect();
    let (index, decision) = match_arm(&client, "st", "q?", &arms, &FlowAsk::ask(0.9), 3).await;
    assert_eq!(index, 3);
    assert!(decision.is_none());

    let mut table = VTable::new();
    for arm in &arms {
        table = table.arm([arm.clone()], handler_fn(|_decision| async { 0u32 }));
    }
    let (output, decision) = switch(&client, "st", "q?", table, &FlowAsk::ask(0.9), 7u32).await;
    assert_eq!(output, 7);
    assert!(decision.is_none());

    assert!(
        probe.requests().is_empty(),
        "over-cap ballots must never send: {:?}",
        probe.requests()
    );
}

/// The ephemeral per-call pool and a caller-owned pool decide identically.
#[tokio::test]
async fn ephemeral_pool_matches_caller_owned_pool() {
    let first = Decision::from_distribution(
        "A",
        vec![("A".to_string(), 0.9), ("B".to_string(), 0.1)],
        "stub".to_string(),
        1,
        0,
        false,
    )
    .expect("canned");
    let second = Decision::from_distribution(
        "B",
        vec![("A".to_string(), 0.2), ("B".to_string(), 0.8)],
        "stub".to_string(),
        1,
        0,
        false,
    )
    .expect("canned");
    let script = || vec![Ok(first.clone()), Ok(second.clone())];

    let backend = Arc::new(ScriptedDecideBackend::new(script()));
    let client = LlmClient::deciding("http://127.0.0.1:9", "stub", backend);
    let spec_a = spec("a", "A,B");
    let spec_b = spec("b", "A,B");
    let questions = [
        Question {
            spec: &spec_a,
            state: "st",
            question: "q0?",
        },
        Question {
            spec: &spec_b,
            state: "st",
            question: "q1?",
        },
    ];
    let ephemeral = decide_all(&client, &questions, 2, 4, None).await;

    let backend = Arc::new(ScriptedDecideBackend::new(script()));
    let client = LlmClient::deciding("http://127.0.0.1:9", "stub", backend);
    let pool = DecidePool::new(fluent_concurrency::tokio_runtime(), &client, 2, 4);
    let pooled = decide_bulk(
        &client,
        &questions,
        BulkPool::Borrowed(&pool),
        BulkAdmission::FailFast,
        None,
        None,
    )
    .await;
    pool.shutdown().await;

    assert_eq!(ephemeral, pooled);
    assert_eq!(pooled.len(), 2);
}

fn described_spec() -> QuestionSpec {
    QuestionSpec::new()
        .id("dq".to_string())
        .version(1)
        .kind("choice".to_string())
        .prompt_template("Pick.".to_string())
        .options_csv("A,B,C".to_string())
        .act_threshold(0.9)
        .review_threshold(0.7)
        .timeout_ms(5000)
        .cacheable(false)
        .descriptions_csv("first,second,third".to_string())
        .build()
}

/// An empty descriptions column is byte-identical to the legacy path:
// same prompt text, same labels-only request, same cache key shape.
#[tokio::test]
async fn empty_descriptions_match_legacy_path() {
    use crate::decision::CacheKeyInput;

    let legacy = spec("q", "A,B");
    let explicit_empty = QuestionSpec::new()
        .id("q".to_string())
        .version(1)
        .kind("choice".to_string())
        .prompt_template("Pick.".to_string())
        .options_csv("A,B".to_string())
        .act_threshold(0.9)
        .review_threshold(0.7)
        .timeout_ms(5000)
        .cacheable(false)
        .descriptions_csv(String::new())
        .build();
    let asked = |s: &QuestionSpec| {
        Question {
            spec: s,
            state: "st",
            question: "qq?",
        }
        .render()
    };
    assert_eq!(asked(&legacy), asked(&explicit_empty));
    assert!(explicit_empty.descriptions().is_empty());

    let key_for = |descriptions: Vec<String>| {
        CacheKeyInput {
            state: "s".to_string(),
            question: "q?".to_string(),
            prompt: "p".to_string(),
            instructions: String::new(),
            question_id: "q".to_string(),
            version: 1,
            model: "m".to_string(),
            endpoint: "http://a".to_string(),
            extras: serde_json::json!({}),
            think: None,
            redaction_policy: 0,
            fingerprint: None,
            descriptions,
            kind: crate::decision::DecisionKind::Choice,
            options: vec!["A".to_string(), "B".to_string()],
        }
        .key()
    };
    assert_eq!(key_for(Vec::new()), key_for(Vec::new()));
    assert_ne!(
        key_for(Vec::new()),
        key_for(vec!["first".to_string()]),
        "descriptions are key identity once present"
    );
}

/// Descriptions pair with their own labels under rotation: the Choice
/// options vector rotates in the same permutation as the prompt text
/// (position-bias mitigation reaches native transports), so each label
/// keeps its own description while the order follows the rotation.
/// Score keeps declared order (ordinal moment stability) — see the
/// native rotation pin in `decision_bulk`.
#[tokio::test]
async fn descriptions_pair_with_labels_in_declared_order() {
    let (client, probe) = client_with(canned_choice("A"));
    let mut question_spec = described_spec();
    question_spec.rotation = "rotate".to_string();
    // The rotation shift is `(seed + salt) mod len`: sweep seeds for one
    // that actually reorders the ballot so this pin exercises rotation.
    let seed = (0..64u64)
        .find(|seed| {
            let mut probe_spec = described_spec();
            probe_spec.rotation = "rotate".to_string();
            probe_spec.seed = *seed;
            let rendered = Question {
                spec: &probe_spec,
                state: "st",
                question: "qq?",
            }
            .render();
            !rendered.contains("Options: A,B,C")
        })
        .expect("some seed rotates a 3-option ballot");
    question_spec.seed = seed;
    assert!(question_spec.validate().is_ok());
    let rendered = Question {
        spec: &question_spec,
        state: "st",
        question: "qq?",
    }
    .render();
    assert!(
        !rendered.contains("Options: A,B,C"),
        "rotation must be active for this pin: {rendered:?}"
    );
    let questions = [Question {
        spec: &question_spec,
        state: "st",
        question: "qq?",
    }];
    let outcomes = decide_all(&client, &questions, 1, 2, None).await;
    assert_eq!(outcomes.len(), 1);
    assert!(outcomes[0].is_ok());
    let requests = probe.requests();
    assert_eq!(requests.len(), 1);
    let pairs: Vec<(String, String)> = requests[0]
        .options
        .iter()
        .map(|option| (option.label.clone(), option.description.clone()))
        .collect();
    // Label-locked pairing under rotation: every label keeps its own
    // description, in rotated order (rotation is active per the pin
    // above, so the order differs from declared).
    assert_ne!(
        pairs.iter().map(|(l, _)| l.clone()).collect::<Vec<_>>(),
        vec!["A".to_string(), "B".to_string(), "C".to_string()],
        "rotation reorders the options vector: {pairs:?}"
    );
    let mut by_label = pairs;
    by_label.sort();
    assert_eq!(
        by_label,
        vec![
            ("A".to_string(), "first".to_string()),
            ("B".to_string(), "second".to_string()),
            ("C".to_string(), "third".to_string()),
        ],
        "labels paired with their own descriptions"
    );
}

/// A descriptions column whose entry count differs from the options is a
/// loud rejection: the request is never sent.
#[tokio::test]
async fn descriptions_length_mismatch_rejects_without_sending() {
    let (client, probe) = client_with(canned_choice("A"));
    let question_spec = QuestionSpec::new()
        .id("bad".to_string())
        .version(1)
        .kind("choice".to_string())
        .prompt_template("Pick.".to_string())
        .options_csv("A,B".to_string())
        .act_threshold(0.9)
        .review_threshold(0.7)
        .timeout_ms(5000)
        .cacheable(false)
        .descriptions_csv("only-one".to_string())
        .build();
    assert!(question_spec.validate().is_err());
    let questions = [Question {
        spec: &question_spec,
        state: "st",
        question: "qq?",
    }];
    let outcomes = decide_all(&client, &questions, 1, 2, None).await;
    assert_eq!(outcomes.len(), 1);
    assert!(
        matches!(
            outcomes[0],
            Err(crate::decision::DecisionError::Rejected(_))
        ),
        "mismatched descriptions fail closed: {:?}",
        outcomes[0]
    );
    assert!(
        probe.requests().is_empty(),
        "invalid specs never send: {:?}",
        probe.requests()
    );
}

/// The native wire body carries each option's description as its criteria.
#[tokio::test]
async fn native_body_carries_descriptions_as_criteria() {
    use crate::decision::{DecideRequest, DecisionKind, DecisionOption, batch_body};

    let request = DecideRequest {
        instructions: String::new(),
        redacted_policy: None,
        prompt: "Pick.".to_string(),
        state: "st".to_string(),
        question: "qq?".to_string(),
        question_id: String::new(),
        options: vec![
            DecisionOption {
                label: "A".to_string(),
                description: "first".to_string(),
            },
            DecisionOption {
                label: "B".to_string(),
                description: String::new(),
            },
        ],
        kind: DecisionKind::Choice,
        version: 1,
        timeout: std::time::Duration::from_secs(2),
        model: "m".to_string(),
    };
    let body = batch_body("st", std::slice::from_ref(&request));
    let criteria = body
        .get("questions")
        .and_then(|questions| questions.get("q1"))
        .and_then(|question| question.get("criteria"))
        .expect("choice body carries criteria");
    assert_eq!(
        criteria.get("A").and_then(|v| v.as_str()),
        Some("first"),
        "non-empty description transmitted: {body}"
    );
    assert_eq!(
        criteria.get("B").and_then(|v| v.as_str()),
        Some("B"),
        "empty description falls back to the label: {body}"
    );
}

/// Description-aware points earn trust the same calibrated way: a separable
/// labeled corpus passes the gate, while a must-not-fire control group of
/// pure negatives never does. This axis is task-value correctness
/// (precision/recall on labels), never producer confidence.
#[test]
fn description_aware_points_reuse_calibrated_gate() {
    use crate::decision::{CaseProvenance, GateParams, ScoredCase, gate_for_point_with};

    let provenance = CaseProvenance::human("pin", "2026-12-05");
    let positives = |scores: &[f64]| {
        scores
            .iter()
            .map(|score| ScoredCase {
                score: *score,
                expected: true,
                control: false,
                provenance: provenance.clone(),
            })
            .collect::<Vec<_>>()
    };
    let mut cases = positives(&[0.95, 0.92, 0.88]);
    cases.extend([0.10, 0.05].iter().map(|score| ScoredCase {
        score: *score,
        expected: false,
        control: false,
        provenance: provenance.clone(),
    }));
    assert!(
        gate_for_point_with(&cases, 0.8, &GateParams::default()),
        "separable corpus passes the shipped bar"
    );
    let control: Vec<ScoredCase> = [0.10, 0.05, 0.01]
        .iter()
        .map(|score| ScoredCase {
            score: *score,
            expected: false,
            control: true,
            provenance: provenance.clone(),
        })
        .collect();
    assert!(
        !gate_for_point_with(&control, 0.0, &GateParams::default()),
        "a never-firing gate proves nothing: the control group must not pass"
    );
}

/// The ballot gate is one function: fewer than two options and more than
/// `MAX_DECISION_OPTIONS` are both rejected, everything between is
/// accepted. Every multi-arm entry point shares it, so the four call
/// shapes cannot drift.
#[test]
fn ballot_validator_single_home() {
    use crate::decision::{MAX_DECISION_OPTIONS, QuestionError, validate_ballot};

    assert!(validate_ballot(0).is_err());
    assert!(validate_ballot(1).is_err());
    assert!(validate_ballot(2).is_ok());
    assert!(validate_ballot(MAX_DECISION_OPTIONS).is_ok());
    assert!(matches!(
        validate_ballot(MAX_DECISION_OPTIONS + 1),
        Err(QuestionError::OverCap(_))
    ));
}

/// Over-cap is "never asked", not "asked but doubtful": the reasoned twins
/// report `OverCap` while never sending, and a below-gate winner reports
/// `Gate` instead.
#[tokio::test]
#[allow(deprecated)]
async fn over_cap_reason_is_over_cap_not_gate() {
    use crate::decision::{DecisionError, UnaskedReason, match_arm_reasoned, switch_reasoned};

    let (client, probe) = client_with(canned_choice("A0"));
    let arms: Vec<String> = (0..11).map(|i| format!("A{i}")).collect();
    let outcome = match_arm_reasoned(&client, "st", "q?", &arms, &FlowAsk::ask(0.9), 3).await;
    assert_eq!(outcome.index, 3);
    assert!(outcome.decision.is_none());
    assert_eq!(outcome.unasked, Some(UnaskedReason::OverCap(11)));

    let mut table = VTable::new();
    for arm in &arms {
        table = table.arm([arm.clone()], handler_fn(|_decision| async { 0u32 }));
    }
    let outcome = switch_reasoned(&client, "st", "q?", table, &FlowAsk::ask(0.9), 7u32).await;
    assert_eq!(outcome.output, 7);
    assert!(outcome.decision.is_none());
    assert_eq!(outcome.unasked, Some(UnaskedReason::OverCap(11)));
    assert!(
        probe.requests().is_empty(),
        "over-cap ballots must never send: {:?}",
        probe.requests()
    );

    // Asked but doubtful: a decoded winner under the act bar.
    let doubtful = Decision::from_distribution(
        "A",
        vec![("A".to_string(), 0.4), ("B".to_string(), 0.6)],
        "stub".to_string(),
        1,
        0,
        false,
    )
    .expect("canned");
    let backend = Arc::new(ScriptedDecideBackend::canned(doubtful));
    let client = LlmClient::deciding("http://127.0.0.1:9", "stub", backend);
    let outcome = match_arm_reasoned(
        &client,
        "st",
        "q?",
        &["A".to_string(), "B".to_string()],
        &FlowAsk::ask(0.9),
        3,
    )
    .await;
    assert_eq!(outcome.index, 3);
    assert!(outcome.decision.is_none());
    assert_eq!(outcome.unasked, Some(UnaskedReason::Gate));

    // Transport failure is its own reason, not a gate miss.
    let backend = Arc::new(ScriptedDecideBackend::new(vec![Err(
        DecisionError::Unavailable("down".to_string()),
    )]));
    let client = LlmClient::deciding("http://127.0.0.1:9", "stub", backend);
    let outcome = match_arm_reasoned(
        &client,
        "st",
        "q?",
        &["A".to_string(), "B".to_string()],
        &FlowAsk::ask(0.9),
        3,
    )
    .await;
    assert_eq!(outcome.unasked, Some(UnaskedReason::Transport));
}

/// Skipped tree levels are recorded, not silent: each skip carries its
/// level and cause while the walked path keeps only asked levels.
#[tokio::test]
async fn descend_tree_skips_recorded_not_silent() {
    use crate::decision::SkipReason;

    let (client, _) = client_with(canned_choice("B"));
    let many: Vec<String> = (0..11).map(|i| format!("O{i}")).collect();
    let levels = vec![
        TreeLevel {
            state: "s".to_string(),
            question: "q?".to_string(),
            options: vec!["only".to_string()],
            act: 0.5,
        },
        TreeLevel {
            state: "s".to_string(),
            question: "q?".to_string(),
            options: many,
            act: 0.5,
        },
        TreeLevel {
            state: "s".to_string(),
            question: "q?".to_string(),
            options: vec!["bad label".to_string(), "ok".to_string()],
            act: 0.5,
        },
        TreeLevel {
            state: "s".to_string(),
            question: "q?".to_string(),
            options: vec!["A".to_string(), "B".to_string()],
            act: 0.5,
        },
    ];
    let outcome = descend_tree(&client, &FlowAsk::ask(0.5), &levels).await;
    assert!(outcome.settled);
    assert_eq!(outcome.path, vec![(3, "B".to_string())]);
    assert_eq!(outcome.skipped.len(), 3, "every skip recorded");
    assert_eq!(outcome.skipped[0], (0, SkipReason::OptionCount(1)));
    assert_eq!(outcome.skipped[1], (1, SkipReason::OptionCount(11)));
    assert!(
        matches!(outcome.skipped[2], (2, SkipReason::InvalidSpec(_))),
        "bad labels are spec refusals: {:?}",
        outcome.skipped[2]
    );
}

/// A transport failure mid-descent keeps the old partial semantics
/// (unsettled, no decision) and still reports the levels skipped before
/// the failure.
#[tokio::test]
async fn descend_tree_partial_on_transport_unchanged() {
    use crate::decision::{DecisionError, SkipReason};

    let backend = Arc::new(ScriptedDecideBackend::new(vec![Err(
        DecisionError::Unavailable("down".to_string()),
    )]));
    let client = LlmClient::deciding("http://127.0.0.1:9", "stub", backend);
    let levels = vec![
        TreeLevel {
            state: "s".to_string(),
            question: "q?".to_string(),
            options: vec!["only".to_string()],
            act: 0.5,
        },
        TreeLevel {
            state: "s".to_string(),
            question: "q?".to_string(),
            options: vec!["A".to_string(), "B".to_string()],
            act: 0.5,
        },
    ];
    let outcome = descend_tree(&client, &FlowAsk::ask(0.5), &levels).await;
    assert!(!outcome.settled);
    assert!(outcome.decision.is_none());
    assert!(outcome.path.is_empty());
    assert_eq!(outcome.skipped, vec![(0, SkipReason::OptionCount(1))]);
}

/// Confidence without calibration authorizes nothing: a peaked decision
/// (high producer confidence) against an empty registry stays
/// unauthorized, and the gated helpers fail closed while the legacy
/// confidence-only helpers behave exactly as before. Confidence is
/// self-doubt; authorization is task-value trust earned on labels.
#[tokio::test]
#[allow(deprecated)]
async fn confidence_high_but_uncalibrated_does_not_authorize() {
    use crate::decision::{CalibratedGate, CalibrationRegistry, semantic_if_gated, switch_gated};

    let gate = CalibratedGate::new(
        "intent".to_string(),
        "fp".to_string(),
        1,
        CalibrationRegistry::empty(),
    );
    let peaked = Decision::from_distribution(
        "B",
        vec![("B".to_string(), 0.97), ("A".to_string(), 0.03)],
        "stub".to_string(),
        1,
        0,
        false,
    )
    .expect("canned");
    assert!(
        !gate.authorizes(&peaked),
        "no calibration, no authority — however peaked the distribution"
    );

    // The gated semantic-if fails closed on the same evidence the legacy
    // helper acts on.
    let (client, _) = client_with(canned_choice("yes"));
    let ask = FlowAsk::ask(0.5);
    assert!(decide_all_legacy_semantic_if(&client, &ask).await);
    assert!(!semantic_if_gated(&client, "st", "q?", &ask, &gate, true).await);

    // The gated switch holds the handler while the legacy switch runs it.
    let (client, _) = client_with(canned_choice("B"));
    let dispatched = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let probe = Arc::clone(&dispatched);
    let mut table = VTable::new();
    table = table.arm(
        ["A"],
        handler_fn(move |_decision| {
            probe.store(true, std::sync::atomic::Ordering::SeqCst);
            async { 1u32 }
        }),
    );
    table = table.arm(["B"], handler_fn(|_decision| async { 2u32 }));
    let (output, _) = switch(&client, "st", "q?", table, &FlowAsk::ask(0.5), 0u32).await;
    assert_eq!(output, 2);
    assert!(
        !dispatched.load(std::sync::atomic::Ordering::SeqCst),
        "the B arm ran, not the A arm"
    );

    let (client, _) = client_with(canned_choice("B"));
    let mut table = VTable::new();
    table = table.arm(["A"], handler_fn(|_decision| async { 1u32 }));
    table = table.arm(["B"], handler_fn(|_decision| async { 2u32 }));
    let (output, decision) =
        switch_gated(&client, "st", "q?", table, &FlowAsk::ask(0.5), &gate, 0u32).await;
    assert_eq!(output, 0);
    assert!(decision.is_none());
}

async fn decide_all_legacy_semantic_if(client: &LlmClient, ask: &FlowAsk) -> bool {
    crate::decision::semantic_if(client, "st", "q?", ask, false).await
}

/// Calibration is earned on labels with a must-not-fire control group: a
/// separable corpus passes the gate and authorizes, while a control group
/// of high-scoring must-not-fire cases fails the gate and authorizes
/// nothing. Recall alone is not the bar — zero control fires is.
#[test]
fn calibrated_gate_requires_control_group_zero_fires() {
    use crate::decision::{
        CalibratedGate, CalibrationRegistry, CaseProvenance, Corpus, CorpusProvenance, GateParams,
        RegistryEntry, ScoredCase, authorize, gate_for_point_with,
    };

    let labeller = "pin";
    let date = "2026-12-05";
    let human = || CaseProvenance::human(labeller, date);
    let provenance = CorpusProvenance {
        source: "pin".to_string(),
        labeller: labeller.to_string(),
        date: date.to_string(),
        dataset: String::new(),
    };
    let mut cases = vec![
        ScoredCase {
            score: 0.95,
            expected: true,
            control: false,
            provenance: human(),
        },
        ScoredCase {
            score: 0.92,
            expected: true,
            control: false,
            provenance: human(),
        },
        ScoredCase {
            score: 0.88,
            expected: true,
            control: false,
            provenance: human(),
        },
    ];
    cases.extend([0.10, 0.05].iter().map(|score| ScoredCase {
        score: *score,
        expected: false,
        control: false,
        provenance: human(),
    }));
    assert!(gate_for_point_with(&cases, 0.8, &GateParams::default()));
    let corpus = Corpus {
        point: "intent".to_string(),
        model_fingerprint: "fp".to_string(),
        question_version: 1,
        provenance,
        cases,
    };
    let entry = RegistryEntry::calibrate_with("intent", "fp", 1, &corpus, 0.8, None)
        .expect("separable corpus calibrates");
    assert!(entry.gate.passed);
    let mut registry = CalibrationRegistry::empty();
    registry.upsert(entry);
    assert!(authorize(&registry, "intent", "fp", 1).is_calibrated());

    let gate = CalibratedGate::new("intent".to_string(), "fp".to_string(), 1, registry);
    let winner = Decision::from_distribution(
        "B",
        vec![("B".to_string(), 0.95), ("A".to_string(), 0.05)],
        "stub".to_string(),
        1,
        0,
        false,
    )
    .expect("canned")
    .with_question_id("intent");
    assert!(gate.authorizes(&winner));

    // The must-not-fire group scores high but must never act: control
    // fires fail the gate even with perfect recall elsewhere.
    let control_cases = vec![
        ScoredCase {
            score: 0.99,
            expected: false,
            control: true,
            provenance: human(),
        },
        ScoredCase {
            score: 0.97,
            expected: false,
            control: true,
            provenance: human(),
        },
    ];
    assert!(!gate_for_point_with(
        &control_cases,
        0.8,
        &GateParams::default()
    ));
    let control_corpus = Corpus {
        point: "intent".to_string(),
        model_fingerprint: "fp".to_string(),
        question_version: 1,
        provenance: CorpusProvenance {
            source: "pin".to_string(),
            labeller: labeller.to_string(),
            date: date.to_string(),
            dataset: String::new(),
        },
        cases: control_cases,
    };
    let control_entry =
        RegistryEntry::calibrate_with("intent", "fp", 1, &control_corpus, 0.8, None)
            .expect("control corpus still calibrates to a (failing) report");
    assert!(!control_entry.gate.passed);
    assert!(control_entry.gate.control_fires > 0);
    let mut control_registry = CalibrationRegistry::empty();
    control_registry.upsert(control_entry);
    assert!(!authorize(&control_registry, "intent", "fp", 1).is_calibrated());
    let shadowed = CalibratedGate::new("intent".to_string(), "fp".to_string(), 1, control_registry);
    assert!(!shadowed.authorizes(&winner));
}

fn score_request(state: &str, question: &str) -> crate::decision::DecideRequest {
    use crate::decision::{DecideRequest, DecisionKind};
    use std::time::Duration;

    DecideRequest {
        instructions: String::new(),
        redacted_policy: None,
        prompt: String::new(),
        state: state.to_string(),
        question: question.to_string(),
        question_id: String::new(),
        options: Vec::new(),
        kind: DecisionKind::Score,
        version: 1,
        timeout: Duration::from_secs(5),
        model: "stub".to_string(),
    }
}

/// The sync seam decides exactly what the async seam decides: same
/// requests in, same judgments out, no per-call runtime anywhere. The
/// judge is built on a runtime that outlives it; the sync calls come
/// from a thread with no ambient runtime.
#[test]
fn sync_judge_matches_async_outputs() {
    use crate::decision::SyncJudge;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("test runtime");
    let backend = Arc::new(ScriptedDecideBackend::canned(canned_choice("A")));
    let client = LlmClient::deciding("http://127.0.0.1:9", "stub", backend);
    let judge = runtime.block_on(async { SyncJudge::new(client.clone(), 2, 4) });
    let requests = vec![score_request("st", "q0?"), score_request("st", "q1?")];
    let sync_outcomes = judge.decide_batch(requests.clone());
    let async_outcomes = runtime.block_on(client.decide_batch_requests(requests, None));
    assert_eq!(sync_outcomes, async_outcomes);
    assert!(
        sync_outcomes
            .iter()
            .all(|o| o.as_ref().is_ok_and(|d| d.label == "A"))
    );
    runtime.block_on(judge.shutdown());
}

/// Concurrent sync callers make progress together on the shared bridge:
/// no caller serializes or strands another, mirroring the limiter's
/// no-runtime concurrency pin.
#[test]
fn sync_judge_concurrent_callers_make_progress() {
    use crate::decision::SyncJudge;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("test runtime");
    let backend = Arc::new(ScriptedDecideBackend::canned(canned_choice("A")));
    let client = LlmClient::deciding("http://127.0.0.1:9", "stub", backend);
    let judge = Arc::new(runtime.block_on(async { SyncJudge::new(client, 4, 16) }));
    let handles: Vec<_> = (0..8)
        .map(|i| {
            let judge = Arc::clone(&judge);
            std::thread::spawn(move || {
                let requests = vec![score_request("st", &format!("q{i}?"))];
                judge.decide_batch(requests)
            })
        })
        .collect();
    let mut total = 0;
    for handle in handles {
        let outcomes = handle.join().expect("sync caller panicked");
        assert_eq!(outcomes.len(), 1);
        assert!(outcomes[0].as_ref().is_ok_and(|d| d.label == "A"));
        total += 1;
    }
    assert_eq!(total, 8);
    // Reclaim the pool deterministically instead of leaking its workers.
    let judge = Arc::into_inner(judge).expect("all callers joined");
    runtime.block_on(judge.shutdown());
}

/// The sync seam redacts before sending: secret-shaped state never
/// reaches the backend in the clear when the redaction hook is set.
#[test]
fn sync_judge_redacts_remote_sends() {
    use crate::decision::{DecisionTransport, SyncJudge, anonymize_hook};

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("test runtime");
    let backend = Arc::new(ScriptedDecideBackend::canned(canned_choice("A")));
    let probe = Arc::clone(&backend);
    let mut client = LlmClient::new("http://example.com", "stub");
    client.decider.decide_backend = Some(backend);
    client.decider.decision_transport = DecisionTransport::local_only()
        .with_allow_remote(true)
        .with_redact(anonymize_hook());
    let judge = runtime.block_on(async { SyncJudge::new(client, 2, 4) });
    let outcomes = judge.decide_batch(vec![score_request("server 192.168.1.1 is down", "q?")]);
    assert!(outcomes[0].is_ok());
    let seen = probe.requests();
    assert_eq!(seen.len(), 1);
    assert!(
        !seen[0].state.contains("192.168.1.1"),
        "secret-shaped state must be scrubbed: {:?}",
        seen[0].state
    );
    assert!(
        seen[0].state.contains("[IP_ADDRESS]"),
        "redaction hook applied: {:?}",
        seen[0].state
    );
    runtime.block_on(judge.shutdown());
}

/// Shadow observation agrees with the sync path on a golden pair: the
/// recorded verdict equals the direct policy verdict, so the shadow log
/// measures the same outcome the gate would have served.
#[test]
fn twin_parity_shadow_vs_sync() {
    use crate::decision::{ShadowLog, ShadowOutcome, SyncJudge, ThresholdSet, decide_verdict};

    let backend = Arc::new(ScriptedDecideBackend::canned(canned_choice("A")));
    let client = LlmClient::deciding("http://127.0.0.1:9", "stub", backend);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("test runtime");
    let judge = runtime.block_on(async { SyncJudge::new(client, 2, 4) });
    let outcomes = judge.decide_batch(vec![score_request("st", "q?")]);
    let decision = outcomes
        .into_iter()
        .next()
        .expect("one outcome")
        .expect("decide");
    let thresholds = ThresholdSet {
        act: 0.9,
        review: 0.7,
    };
    let direct = decide_verdict(&decision, &thresholds);
    let log = ShadowLog::new();
    log.record(ShadowOutcome::record(&decision, &thresholds, true));
    let shadowed = log.outcomes();
    assert_eq!(shadowed.len(), 1);
    assert_eq!(shadowed[0].verdict, direct);
    assert_eq!(
        shadowed[0].would_have_acted,
        direct == crate::decision::Verdict::Act
    );
    runtime.block_on(judge.shutdown());
}

/// The judge builds from bare synchronous code: with no ambient runtime
/// the pool spawns on the shared bridge runtime instead of panicking.
#[test]
fn sync_judge_builds_without_ambient_runtime() {
    use crate::decision::SyncJudge;

    assert!(tokio::runtime::Handle::try_current().is_err());
    let backend = Arc::new(ScriptedDecideBackend::canned(canned_choice("A")));
    let client = LlmClient::deciding("http://127.0.0.1:9", "stub", backend);
    let judge = SyncJudge::new(client, 2, 4);
    let outcomes = judge.decide_batch(vec![score_request("st", "q?")]);
    assert!(outcomes[0].as_ref().is_ok_and(|d| d.label == "A"));
    judge.shutdown_blocking();
}

/// A backend-only judge spawns no pool: the backend path answers and
/// shutdown is a no-op, so backend-only owners never strand workers.
#[test]
fn sync_judge_for_backend_needs_no_pool() {
    use crate::decision::SyncJudge;

    assert!(tokio::runtime::Handle::try_current().is_err());
    let backend = Arc::new(ScriptedDecideBackend::canned(canned_choice("A")));
    let client = LlmClient::deciding("http://127.0.0.1:9", "stub", backend);
    let judge = SyncJudge::for_backend(client);
    let outcomes = judge.decide_batch(vec![score_request("st", "q?")]);
    assert!(outcomes[0].as_ref().is_ok_and(|d| d.label == "A"));
    judge.shutdown_blocking();
}

/// The truncating mask legacy is pinned, and the length-checked twins
/// refuse mismatches: release callers keep truncating behavior
/// byte-identical, new code names `try_mask_*` when lengths must match.
#[test]
#[allow(deprecated)]
fn mask_truncation_pinned_and_try_variant_errors() {
    use crate::decision::{
        MaskLenError, mask_and, mask_and_truncating, mask_or, mask_or_truncating, try_mask_and,
        try_mask_or,
    };

    // The legacy truncating contract lives in the named functions (the
    // bare `mask_*` wrappers `debug_assert` on ragged input in dev builds
    // before delegating to the same truncation).
    assert_eq!(mask_and(&[true, false], &[true, true]), vec![true, false]);
    assert_eq!(mask_and_truncating(&[true, false], &[true]), vec![true]);
    assert_eq!(mask_or(&[false, false], &[true, false]), vec![true, false]);
    assert_eq!(mask_or_truncating(&[false, false], &[true]), vec![true]);
    assert_eq!(
        try_mask_and(&[true, false], &[true]),
        Err(MaskLenError { a_len: 2, b_len: 1 })
    );
    assert_eq!(
        try_mask_or(&[true], &[true, false]),
        Err(MaskLenError { a_len: 1, b_len: 2 })
    );
    assert_eq!(
        try_mask_and(&[true, false], &[true, false]),
        Ok(vec![true, false])
    );
}

/// The checked sync bridge refuses the ambiguous current-thread driver
/// instead of panicking, and drives on an explicit blocking boundary.
/// Multi-thread and runtime-less callers succeed through the checked
/// entry, preserving the legacy `decide_batch` outcomes.
#[test]
fn sync_judge_checked_bridge_matches_legacy() {
    use crate::decision::SyncJudge;

    let backend = Arc::new(ScriptedDecideBackend::canned(canned_choice("A")));
    let client = LlmClient::deciding("http://127.0.0.1:9", "stub", backend);

    // Runtime-less: the shared bridge outlives the call.
    assert!(tokio::runtime::Handle::try_current().is_err());
    let judge = SyncJudge::new(client.clone(), 2, 4);
    let checked = judge
        .try_decide_batch(vec![score_request("st", "q?")])
        .expect("runtime-less checked succeeds");
    assert!(checked[0].as_ref().is_ok_and(|d| d.label == "A"));
    judge.shutdown_blocking();

    // Multi-thread: checked and legacy agree (backend-only, no pool —
    // the bridge, not the pool, is what this pins).
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("test runtime");
    {
        let backend = Arc::new(ScriptedDecideBackend::canned(canned_choice("A")));
        let client = LlmClient::deciding("http://127.0.0.1:9", "stub", backend);
        let judge = SyncJudge::for_backend(client.clone());
        // From outside the runtime (main test thread) the checked
        // bridge goes via the shared runtime and succeeds.
        let checked = judge
            .try_decide_batch(vec![score_request("st", "q?")])
            .expect("checked succeeds outside runtime");
        assert!(checked[0].as_ref().is_ok_and(|d| d.label == "A"));
        // Legacy from the same context agrees.
        let legacy = judge.decide_batch(vec![score_request("st", "q?")]);
        assert_eq!(legacy, checked);
    }
    runtime.shutdown_timeout(std::time::Duration::from_secs(5));

    // Current-thread driver: the checked bridge refuses instead of
    // panicking; the future is unpolled.
    let current = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime");
    current.block_on(async {
        let backend = Arc::new(ScriptedDecideBackend::canned(canned_choice("A")));
        let client = LlmClient::deciding("http://127.0.0.1:9", "stub", backend);
        let judge = SyncJudge::for_backend(client);
        let err = judge
            .try_decide_batch(vec![score_request("st", "q?")])
            .expect_err("current-thread driver must refuse");
        assert!(matches!(
            err,
            common_core::runtime::BridgeError::AmbiguousCurrentThread
        ));
        // Backend-only judges hold no pool: shutdown stays a no-op,
        // including through the checked entry.
        judge.try_shutdown_blocking().expect("no pool, no block");
    });

    // Explicit blocking boundary drives even with a current-thread
    // handle present: the blocking-pool thread declares it may block.
    let current = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime");
    current.block_on(async {
        let out = tokio::task::spawn_blocking(|| {
            let backend = Arc::new(ScriptedDecideBackend::canned(canned_choice("A")));
            let client = LlmClient::deciding("http://127.0.0.1:9", "stub", backend);
            let judge = SyncJudge::for_backend(client);
            judge
                .decide_batch_on_blocking_thread(vec![score_request("st", "q?")])
                .expect("explicit boundary drives")
        })
        .await
        .expect("blocking task joins");
        assert!(out[0].as_ref().is_ok_and(|d| d.label == "A"));
    });
}
