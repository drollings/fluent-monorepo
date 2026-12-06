//! Native `/v1/systemone` transport tests.

use crate::decision::{
    DecideBackend, DecideRequest, DecisionError, DecisionKind, DecisionOption, SystemOneBackend,
    SystemOneSupport, batch_body, decision_from_answer,
};

fn choice_request(label_a: &str, label_b: &str) -> DecideRequest {
    DecideRequest {
        instructions: String::new(),
        redacted_policy: None,
        prompt: "Pick one.".to_string(),
        state: "query context".to_string(),
        question: "Which label?".to_string(),
        question_id: String::new(),
        options: vec![
            DecisionOption {
                label: label_a.to_string(),
                description: "first".to_string(),
            },
            DecisionOption {
                label: label_b.to_string(),
                description: "second".to_string(),
            },
        ],
        kind: DecisionKind::Choice,
        version: 3,
        timeout: std::time::Duration::from_secs(2),
        model: "decision".to_string(),
    }
}

#[test]
fn endpoint_accepts_host_and_v1_bases() {
    assert_eq!(
        SystemOneBackend::endpoint("http://localhost:8080"),
        "http://localhost:8080/v1/systemone"
    );
    assert_eq!(
        SystemOneBackend::endpoint("http://localhost:8080/v1/"),
        "http://localhost:8080/v1/systemone"
    );
}

#[test]
fn choice_answer_maps_distribution() {
    let request = choice_request("Yes", "No");
    let answer = serde_json::json!({
        "type": "choice",
        "choice": "No",
        "probabilities": {"Yes": 0.1, "No": 0.9},
        "confidence": 0.9
    });
    let decision = decision_from_answer(&answer, &request, 7).expect("decision");
    assert_eq!(decision.label, "No");
    assert!((decision.confidence - 0.9).abs() < 1e-9);
    assert_eq!(decision.question_version, 3);
    assert_eq!(decision.latency_ms, 7);
}

#[test]
fn score_answer_maps_legend() {
    let mut request = choice_request("0", "100");
    request.kind = DecisionKind::Score;
    let answer = serde_json::json!({
        "type": "score",
        "score": 100.0,
        "legend": {
            "0": {"score": 0, "description": "irrelevant"},
            "1": {"score": 100, "description": "relevant"}
        },
        "probabilities": {"0": 0.2, "1": 0.8},
        "confidence": 0.8
    });
    let decision = decision_from_answer(&answer, &request, 1).expect("score");
    assert_eq!(decision.label, "100");
    assert!(
        decision
            .distribution
            .iter()
            .any(|(label, p)| label == "100" && *p > 0.7)
    );
}

#[test]
fn noul_answer_maps_yes_no() {
    let mut request = choice_request("Yes", "No");
    request.kind = DecisionKind::Noul;
    let answer = serde_json::json!({"type": "noul", "noul": 0.8});
    let decision = decision_from_answer(&answer, &request, 1).expect("noul");
    assert_eq!(decision.label, "No");
    assert!((decision.confidence - 0.8).abs() < 1e-9);
}

#[test]
fn malformed_answer_is_decode_error() {
    let request = choice_request("Yes", "No");
    let answer = serde_json::json!({"type": "choice", "choice": "No"});
    assert!(matches!(
        decision_from_answer(&answer, &request, 0),
        Err(DecisionError::Decode(_))
    ));
}

/// A score winner absent from the distribution invents mass: the current
/// codec pushes `(label, confidence)` when the legend lacks the winner.
/// Insufficient evidence is a typed `Decode`, never measured mass.
#[test]
fn score_winner_absent_from_distribution_is_decode() {
    let mut request = choice_request("0", "100");
    request.kind = DecisionKind::Score;
    let answer = serde_json::json!({
        "type": "score",
        "score": 50.0,
        "probabilities": {"0": 0.5, "1": 0.5},
        "legend": {"0": {"score": 0}, "1": {"score": 100}},
        "confidence": 0.9
    });
    assert!(
        matches!(
            decision_from_answer(&answer, &request, 0),
            Err(DecisionError::Decode(_))
        ),
        "winner 50 has no mass: must not invent it"
    );
}

/// A choice answer for a score request (or any kind mismatch) is a typed
/// `Decode`: the reply kind must match the requested ballot, never coerce.
#[test]
fn wrong_kind_answer_is_decode() {
    let mut request = choice_request("Yes", "No");
    request.kind = DecisionKind::Score;
    let answer = serde_json::json!({
        "type": "choice",
        "choice": "Yes",
        "probabilities": {"Yes": 0.8, "No": 0.2},
        "confidence": 0.8
    });
    assert!(matches!(
        decision_from_answer(&answer, &request, 0),
        Err(DecisionError::Decode(_))
    ));
}

/// An off-ballot label is a typed `Decode`: unoffered labels never become
/// measured answers.
#[test]
fn off_ballot_label_is_decode() {
    let request = choice_request("Yes", "No");
    let answer = serde_json::json!({
        "type": "choice",
        "choice": "Maybe",
        "probabilities": {"Maybe": 0.7, "Yes": 0.2, "No": 0.1},
        "confidence": 0.7
    });
    assert!(matches!(
        decision_from_answer(&answer, &request, 0),
        Err(DecisionError::Decode(_))
    ));
}

/// Score distributions preserve the declared rung order, not the wire
/// order: the ordinal moment runs over distribution order, so a shuffled
/// wire order must not move the mean.
#[test]
fn score_distribution_preserves_declared_rung_order() {
    let mut request = choice_request("1", "5");
    request.kind = DecisionKind::Score;
    // Declared order deliberately non-lexicographic so a sorted wire map
    // cannot coincide with it by accident.
    request.options = vec![
        DecisionOption {
            label: "3".to_string(),
            description: String::new(),
        },
        DecisionOption {
            label: "1".to_string(),
            description: String::new(),
        },
        DecisionOption {
            label: "5".to_string(),
            description: String::new(),
        },
        DecisionOption {
            label: "2".to_string(),
            description: String::new(),
        },
        DecisionOption {
            label: "4".to_string(),
            description: String::new(),
        },
    ];
    // Wire order shuffled differently again.
    let answer = serde_json::json!({
        "type": "score",
        "score": 5.0,
        "probabilities": {"5": 0.6, "1": 0.1, "3": 0.1, "2": 0.1, "4": 0.1},
        "legend": {
            "5": {"score": 5}, "1": {"score": 1},
            "3": {"score": 3}, "2": {"score": 2}, "4": {"score": 4}
        },
        "confidence": 0.6
    });
    let decision = decision_from_answer(&answer, &request, 0).expect("score");
    let labels: Vec<String> = decision
        .distribution
        .iter()
        .map(|(l, _)| l.clone())
        .collect();
    assert_eq!(
        labels,
        vec!["3", "1", "5", "2", "4"],
        "declared rung order, not wire order: {labels:?}"
    );
}

/// A sparse reply missing a ballot label is a typed `Decode`: partial
/// coverage cannot discriminate the full ballot.
#[test]
fn sparse_probabilities_missing_label_is_decode() {
    let request = choice_request("Yes", "No");
    let answer = serde_json::json!({
        "type": "choice",
        "choice": "Yes",
        "probabilities": {"Yes": 1.0},
        "confidence": 1.0
    });
    assert!(matches!(
        decision_from_answer(&answer, &request, 0),
        Err(DecisionError::Decode(_))
    ));
}

/// Non-finite masses never become measured evidence.
#[test]
fn non_finite_probability_is_decode() {
    let request = choice_request("Yes", "No");
    // Finite masses decode.
    let finite = serde_json::json!({
        "type": "choice",
        "choice": "Yes",
        "probabilities": {"Yes": 0.8, "No": 0.2},
        "confidence": 0.8
    });
    assert!(decision_from_answer(&finite, &request, 0).is_ok());
    // `from_distribution` (the shared mass gate) already rejects
    // non-finite mass; the native codec must route through it, never
    // around it.
    assert!(
        crate::decision::Decision::from_distribution(
            "Yes",
            vec![("Yes".to_string(), f64::INFINITY), ("No".to_string(), 0.2)],
            "m".to_string(),
            1,
            0,
            false,
        )
        .is_err()
    );
}

#[test]
fn batch_body_names_questions_in_order() {
    let body = batch_body(
        "state",
        &[choice_request("Yes", "No"), choice_request("A", "B")],
    );
    assert_eq!(body["model"], "decision");
    assert!(body["questions"]["q1"].is_object());
    assert!(body["questions"]["q2"].is_object());
}

/// Shared state with different questions batches into one POST: the
/// endpoint's shared-state layout is what makes batching valid, and
/// per-question instructions stay per-question.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shared_state_different_questions_share_one_post() {
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method("POST").path("/v1/systemone");
        then.status(200).json_body(serde_json::json!({
            "model": "decision",
            "answers": {
                "q1": {"type": "choice", "choice": "Yes",
                       "probabilities": {"Yes": 0.8, "No": 0.2}, "confidence": 0.8},
                "q2": {"type": "choice", "choice": "No",
                       "probabilities": {"Yes": 0.1, "No": 0.9}, "confidence": 0.9}
            },
            "usage": {"input_tokens": 12, "output_tokens": 0}
        }));
    });
    let backend = SystemOneBackend::new(server.base_url(), Default::default());
    let mut first = choice_request("Yes", "No");
    first.question = "first?".to_string();
    let mut second = choice_request("Yes", "No");
    second.question = "second?".to_string();
    let outcomes = backend.decide_batch(vec![first, second]).await;
    assert_eq!(outcomes.len(), 2);
    assert_eq!(outcomes[0].as_ref().expect("q1").label, "Yes");
    assert_eq!(outcomes[1].as_ref().expect("q2").label, "No");
    mock.assert_hits(1);
}

/// Incompatible models never share a POST: the batch body names one model,
/// so merging different models would misattribute every row after the
/// first. Different states likewise split; per-question instructions ride
/// along, never the shared state.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn incompatible_models_split_posts() {
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method("POST").path("/v1/systemone");
        then.status(200).json_body(serde_json::json!({
            "model": "decision",
            "answers": {
                "q1": {"type": "choice", "choice": "Yes",
                       "probabilities": {"Yes": 0.8, "No": 0.2}, "confidence": 0.8}
            },
            "usage": {"input_tokens": 3, "output_tokens": 0}
        }));
    });
    let backend = SystemOneBackend::new(server.base_url(), Default::default());
    let mut first = choice_request("Yes", "No");
    first.model = "model-a".to_string();
    let mut second = choice_request("Yes", "No");
    second.model = "model-b".to_string();
    let outcomes = backend.decide_batch(vec![first, second]).await;
    assert_eq!(outcomes.len(), 2);
    assert!(
        outcomes.iter().all(Result::is_ok),
        "each model round-trips on its own POST: {outcomes:?}"
    );
    assert_eq!(mock.hits(), 2, "one POST per model");
}

/// Incompatible states never share a POST: unrelated contexts must not be
/// folded into one shared-state body.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn incompatible_states_split_posts() {
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method("POST").path("/v1/systemone");
        then.status(200).json_body(serde_json::json!({
            "model": "decision",
            "answers": {
                "q1": {"type": "choice", "choice": "Yes",
                       "probabilities": {"Yes": 0.8, "No": 0.2}, "confidence": 0.8}
            },
            "usage": {"input_tokens": 3, "output_tokens": 0}
        }));
    });
    let backend = SystemOneBackend::new(server.base_url(), Default::default());
    let mut first = choice_request("Yes", "No");
    first.state = "state-a".to_string();
    let mut second = choice_request("Yes", "No");
    second.state = "state-b".to_string();
    let outcomes = backend.decide_batch(vec![first, second]).await;
    assert_eq!(outcomes.len(), 2);
    assert!(outcomes.iter().all(Result::is_ok));
    assert_eq!(mock.hits(), 2, "one POST per state");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_choice_and_batch_align() {
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method("POST").path("/v1/systemone");
        then.status(200).json_body(serde_json::json!({
            "model": "decision",
            "answers": {
                "q1": {"type": "choice", "choice": "Yes",
                       "probabilities": {"Yes": 0.8, "No": 0.2}, "confidence": 0.8},
                "q2": {"type": "choice", "choice": "No",
                       "probabilities": {"Yes": 0.1, "No": 0.9}, "confidence": 0.9}
            },
            "usage": {"input_tokens": 12, "output_tokens": 0}
        }));
    });
    let backend = SystemOneBackend::new(server.base_url(), Default::default());
    let outcomes = backend
        .decide_batch(vec![
            choice_request("Yes", "No"),
            choice_request("Yes", "No"),
        ])
        .await;
    assert_eq!(outcomes.len(), 2);
    assert_eq!(outcomes[0].as_ref().expect("q1").label, "Yes");
    assert_eq!(outcomes[1].as_ref().expect("q2").label, "No");
    mock.assert_hits(1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_501_is_rejected_not_retried() {
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method("POST").path("/v1/systemone");
        then.status(501).json_body(serde_json::json!({
            "error": {"code": 501, "message": "decision model without text generation"}
        }));
    });
    let backend = SystemOneBackend::new(server.base_url(), Default::default());
    let error = backend
        .decide(choice_request("Yes", "No"))
        .await
        .expect_err("501");
    assert!(matches!(error, DecisionError::Rejected(_)));
    mock.assert_hits(1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn probe_maps_501_to_unsupported() {
    let server = httpmock::MockServer::start();
    server.mock(|when, then| {
        when.method("POST").path("/v1/systemone");
        then.status(501).json_body(serde_json::json!({
            "error": {"code": 501, "message": "decision model without text generation"}
        }));
    });
    let backend = SystemOneBackend::new(server.base_url(), Default::default());
    assert!(matches!(
        backend.probe("decision").await,
        SystemOneSupport::Unsupported { .. }
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn probe_maps_success_to_supported() {
    let server = httpmock::MockServer::start();
    server.mock(|when, then| {
        when.method("POST").path("/v1/systemone");
        then.status(200).json_body(serde_json::json!({
            "model": "decision",
            "answers": {"q1": {"type": "noul", "noul": 0.2}},
            "usage": {"input_tokens": 3, "output_tokens": 0}
        }));
    });
    let backend = SystemOneBackend::new(server.base_url(), Default::default());
    assert_eq!(backend.probe("decision").await, SystemOneSupport::Supported);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn probe_maps_refused_port_to_unreachable() {
    let backend = SystemOneBackend::new("http://127.0.0.1:9", Default::default());
    assert!(matches!(
        backend.probe("decision").await,
        SystemOneSupport::Unreachable { .. }
    ));
}

#[test]
fn endpoint_passthrough_and_suffix_variants() {
    assert_eq!(
        SystemOneBackend::endpoint("http://localhost:8080/v1/systemone"),
        "http://localhost:8080/v1/systemone"
    );
    assert_eq!(
        SystemOneBackend::endpoint("http://localhost:8080/custom/systemone"),
        "http://localhost:8080/custom/systemone"
    );
}

#[test]
fn batch_body_shape_per_kind() {
    let choice = choice_request("Yes", "No");
    let mut score = choice_request("0", "100");
    score.kind = DecisionKind::Score;
    let mut noul = choice_request("Yes", "No");
    noul.kind = DecisionKind::Noul;
    let body = batch_body("state", &[choice, score, noul]);
    assert_eq!(body["model"], "decision");
    assert_eq!(body["state"], "state");
    for qid in ["q1", "q2", "q3"] {
        let q = &body["questions"][qid];
        assert!(q.get("type").is_some(), "{qid} has type");
        assert!(q.get("instructions").is_some(), "{qid} has instructions");
    }
    assert!(body["questions"]["q1"].get("criteria").is_some());
    assert!(body["questions"]["q3"].get("type").is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_post_redacts_options_and_question_direct() {
    use crate::decision::{DecisionTransport, anonymize_hook};
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method("POST")
            .path("/v1/systemone")
            .body_contains("[IP_ADDRESS]");
        then.status(200).json_body(serde_json::json!({
            "model": "decision",
            "answers": {
                "q1": {"type": "choice", "choice": "Yes",
                       "probabilities": {"Yes": 0.8, "No": 0.2}, "confidence": 0.8}
            },
            "usage": {"input_tokens": 3, "output_tokens": 0}
        }));
    });
    let transport = DecisionTransport::local_only().with_redact(anonymize_hook());
    let backend = SystemOneBackend::new(server.base_url(), transport);
    let mut request = choice_request("Yes", "No");
    request.question = "call 192.168.1.1?".to_string();
    request.options[0].description = "via 192.168.1.1 today".to_string();
    let decision = backend.decide(request).await.expect("redacted post");
    assert_eq!(decision.label, "Yes");
    mock.assert_hits(1);
}

#[test]
fn choice_decode_preserves_dual_readout_range() {
    let request = choice_request("Yes", "No");
    let answer = serde_json::json!({
        "type": "choice",
        "choice": "Yes",
        "probabilities": {"Yes": 0.7, "No": 0.3},
        "confidence": 0.7,
        "certainty": 0.12
    });
    let decision = decision_from_answer(&answer, &request, 2).expect("decision");
    assert!((0.0..=1.0).contains(&decision.confidence));
    assert!((0.0..=1.0).contains(&decision.certainty));
}

/// Interleaved states preserve input order with one POST per state.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interleaved_states_preserve_input_order_with_two_posts() {
    use crate::decision::{DecisionKind, DecisionOption};
    fn req(state: &str, question: &str) -> DecideRequest {
        DecideRequest {
            instructions: String::new(),
            redacted_policy: None,
            prompt: "p".to_string(),
            state: state.to_string(),
            question: question.to_string(),
            question_id: String::new(),
            options: vec![
                DecisionOption {
                    label: "A".to_string(),
                    description: String::new(),
                },
                DecisionOption {
                    label: "B".to_string(),
                    description: String::new(),
                },
                DecisionOption {
                    label: "C".to_string(),
                    description: String::new(),
                },
            ],
            kind: DecisionKind::Choice,
            version: 1,
            timeout: std::time::Duration::from_secs(2),
            model: "decision".to_string(),
        }
    }
    let server = httpmock::MockServer::start();
    let s1 = server.mock(|when, then| {
        when.method("POST")
            .path("/v1/systemone")
            .body_contains("S1");
        then.status(200).json_body(serde_json::json!({
            "model": "decision",
            "answers": {
                "q1": {"type": "choice", "choice": "A",
                       "probabilities": {"A": 0.8, "B": 0.1, "C": 0.1}, "confidence": 0.8},
                "q2": {"type": "choice", "choice": "C",
                       "probabilities": {"A": 0.1, "B": 0.1, "C": 0.8}, "confidence": 0.8}
            },
            "usage": {"input_tokens": 1, "output_tokens": 0}
        }));
    });
    let s2 = server.mock(|when, then| {
        when.method("POST")
            .path("/v1/systemone")
            .body_contains("S2");
        then.status(200).json_body(serde_json::json!({
            "model": "decision",
            "answers": {
                "q1": {"type": "choice", "choice": "B",
                       "probabilities": {"A": 0.1, "B": 0.8, "C": 0.1}, "confidence": 0.8}
            },
            "usage": {"input_tokens": 1, "output_tokens": 0}
        }));
    });
    let backend = SystemOneBackend::new(server.base_url(), Default::default());
    let outcomes = backend
        .decide_batch(vec![req("S1", "Q0"), req("S2", "Q1"), req("S1", "Q2")])
        .await;
    assert_eq!(outcomes.len(), 3);
    assert_eq!(outcomes[0].as_ref().expect("q0").label, "A");
    assert_eq!(outcomes[1].as_ref().expect("q1").label, "B");
    assert_eq!(outcomes[2].as_ref().expect("q2").label, "C");
    assert_eq!(s1.hits(), 1);
    assert_eq!(s2.hits(), 1);
}

/// Float-formatted score rungs decode while preserving declared labels.
#[test]
fn float_score_rungs_decode_with_declared_labels() {
    use crate::decision::{DecisionKind, DecisionOption};
    for declared in [vec!["0.0", "0.5", "1.0"], vec!["1.0", "2.0", "3.0"]] {
        let request = DecideRequest {
            instructions: String::new(),
            redacted_policy: None,
            prompt: "p".to_string(),
            state: "s".to_string(),
            question: "q".to_string(),
            question_id: String::new(),
            options: declared
                .iter()
                .map(|label| DecisionOption {
                    label: label.to_string(),
                    description: String::new(),
                })
                .collect(),
            kind: DecisionKind::Score,
            version: 1,
            timeout: std::time::Duration::from_secs(1),
            model: "m".to_string(),
        };
        let mid: f64 = declared[1].parse().unwrap();
        let legend: serde_json::Map<String, serde_json::Value> = declared
            .iter()
            .enumerate()
            .map(|(i, label)| {
                let score: f64 = label.parse().unwrap();
                (format!("k{i}"), serde_json::json!({"score": score}))
            })
            .collect();
        let probabilities: serde_json::Map<String, serde_json::Value> = declared
            .iter()
            .enumerate()
            .map(|(i, _)| {
                let prob = if declared[i] == declared[1] {
                    0.7
                } else {
                    0.15
                };
                (format!("k{i}"), serde_json::json!(prob))
            })
            .collect();
        let answer = serde_json::json!({
            "type": "score",
            "score": mid,
            "legend": legend,
            "probabilities": probabilities,
            "confidence": 0.7
        });
        let decision = decision_from_answer(&answer, &request, 0).expect("float rungs");
        assert_eq!(decision.label, declared[1]);
        let labels: Vec<String> = decision
            .distribution
            .iter()
            .map(|(l, _)| l.clone())
            .collect();
        assert_eq!(labels, declared);
    }
    // Off-ballot winner and missing rung still fail closed.
    let request = DecideRequest {
        instructions: String::new(),
        redacted_policy: None,
        prompt: "p".to_string(),
        state: "s".to_string(),
        question: "q".to_string(),
        question_id: String::new(),
        options: vec![
            DecisionOption {
                label: "0.0".to_string(),
                description: String::new(),
            },
            DecisionOption {
                label: "0.5".to_string(),
                description: String::new(),
            },
            DecisionOption {
                label: "1.0".to_string(),
                description: String::new(),
            },
        ],
        kind: DecisionKind::Score,
        version: 1,
        timeout: std::time::Duration::from_secs(1),
        model: "m".to_string(),
    };
    let off = serde_json::json!({
        "type": "score", "score": 9.9,
        "legend": {"a": {"score": 0.0}, "b": {"score": 0.5}, "c": {"score": 1.0}},
        "probabilities": {"a": 0.3, "b": 0.3, "c": 0.4}
    });
    assert!(matches!(
        decision_from_answer(&off, &request, 0),
        Err(DecisionError::Decode(_))
    ));
    let missing = serde_json::json!({
        "type": "score", "score": 0.5,
        "legend": {"a": {"score": 0.0}, "b": {"score": 0.5}},
        "probabilities": {"a": 0.5, "b": 0.5}
    });
    assert!(matches!(
        decision_from_answer(&missing, &request, 0),
        Err(DecisionError::Decode(_))
    ));
}

#[test]
fn template_reaches_instructions_without_state_duplication() {
    use crate::decision::{PromptPack, QuestionSpec, bulk};
    let pack = PromptPack {
        id: "triage".to_string(),
        version: 2,
        kind: "choice".to_string(),
        template: "TEMPLATE-XYZ classifies the matter.".to_string(),
        options_csv: "A,B".to_string(),
    };
    let spec = QuestionSpec::new()
        .id("q".to_string())
        .version(1)
        .kind("choice".to_string())
        .prompt_template(pack.template.clone())
        .options_csv("A,B".to_string())
        .act_threshold(0.9)
        .review_threshold(0.7)
        .timeout_ms(1000)
        .cacheable(false)
        .build();
    let request =
        bulk::build_request_from_spec("m", &spec, "STATE-SECRET", "Which?").expect("render");
    assert!(
        request.instructions.contains("TEMPLATE-XYZ"),
        "template reaches instructions: {:?}",
        request.instructions
    );
    assert!(
        !request.instructions.contains("STATE-SECRET"),
        "state never duplicates into instructions: {:?}",
        request.instructions
    );
    let body = batch_body("STATE-SECRET", std::slice::from_ref(&request));
    let wire = &body["questions"]["q1"]["instructions"];
    assert!(
        wire.as_str().is_some_and(|s| s.contains("TEMPLATE-XYZ")),
        "wire carries template: {wire}"
    );
    assert!(
        wire.as_str().is_some_and(|s| !s.contains("STATE-SECRET")),
        "wire instructions exclude state: {wire}"
    );
    assert_eq!(body["state"], "STATE-SECRET");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn distinct_states_fan_out_bounded() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    async fn read_body(stream: &mut tokio::net::TcpStream) -> String {
        use tokio::io::AsyncReadExt;
        let mut buf = vec![0u8; 65536];
        let mut len = 0usize;
        let header_end = loop {
            let n = stream.read(&mut buf[len..]).await.unwrap_or(0);
            if n == 0 {
                break len;
            }
            len += n;
            if let Some(end) = buf[..len]
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .map(|i| i + 4)
            {
                break end;
            }
        };
        let content_len = String::from_utf8_lossy(&buf[..header_end])
            .lines()
            .find_map(|l| {
                l.trim()
                    .to_lowercase()
                    .strip_prefix("content-length:")
                    .and_then(|v| v.trim().parse::<usize>().ok())
            })
            .unwrap_or(0);
        let mut body = buf[header_end..len].to_vec();
        while body.len() < content_len {
            let mut chunk = vec![0u8; 8192];
            let n = stream.read(&mut chunk).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..n]);
        }
        String::from_utf8_lossy(&body).to_string()
    }
    let current = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let hits = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let server_current = Arc::clone(&current);
    let server_peak = Arc::clone(&peak);
    let server_hits = Arc::clone(&hits);
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let current = Arc::clone(&server_current);
            let peak = Arc::clone(&server_peak);
            let hits = Arc::clone(&server_hits);
            tokio::spawn(async move {
                use tokio::io::AsyncWriteExt;
                let _ = read_body(&mut stream).await;
                let now = current.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                hits.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                current.fetch_sub(1, Ordering::SeqCst);
                let payload = serde_json::json!({
                    "answers": {"q1": {"type": "choice", "choice": "A",
                        "probabilities": {"A": 0.8, "B": 0.2}}},
                });
                let text = payload.to_string();
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                    text.len()
                );
                let _ = stream.write_all(reply.as_bytes()).await;
            });
        }
    });
    let transport = crate::decision::DecisionTransport::local_only();
    let backend = SystemOneBackend::with_config(
        format!("http://127.0.0.1:{port}"),
        transport,
        crate::decision::SystemOneConfig::builder()
            .max_concurrent_groups(3)
            .build(),
    );
    let mut requests = Vec::new();
    for i in 0..6 {
        let mut request = choice_request("A", "B");
        request.state = format!("state-{i}");
        requests.push(request);
    }
    let outcomes = backend.decide_batch(requests).await;
    assert_eq!(outcomes.len(), 6);
    assert!(
        outcomes
            .iter()
            .all(|o| o.as_ref().is_ok_and(|d| d.label == "A"))
    );
    let peak = peak.load(Ordering::SeqCst);
    assert!(peak > 1, "groups run concurrently, peak={peak}");
    assert!(peak <= 3, "limiter caps concurrency, peak={peak}");
    assert_eq!(hits.load(Ordering::SeqCst), 6);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn transient_failures_retry_then_succeed_with_per_attempt_audit() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    // Loopback server speaking a remote identity: `[::ffff:127.0.0.1]` is
    // not loopback under the decision boundary, but dials 127.0.0.1.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let attempts = Arc::new(AtomicUsize::new(0));
    let server_attempts = Arc::clone(&attempts);
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let n = server_attempts.fetch_add(1, Ordering::SeqCst) + 1;
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = vec![0u8; 65536];
                let mut len = 0usize;
                let header_end = loop {
                    let r = stream.read(&mut buf[len..]).await.unwrap_or(0);
                    if r == 0 {
                        break len;
                    }
                    len += r;
                    if let Some(end) = buf[..len]
                        .windows(4)
                        .position(|w| w == b"\r\n\r\n")
                        .map(|i| i + 4)
                    {
                        break end;
                    }
                };
                let content_len = String::from_utf8_lossy(&buf[..header_end])
                    .lines()
                    .find_map(|l| {
                        l.trim()
                            .to_lowercase()
                            .strip_prefix("content-length:")
                            .and_then(|v| v.trim().parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                let mut seen = len - header_end;
                while seen < content_len {
                    let mut chunk = vec![0u8; 8192];
                    let r = stream.read(&mut chunk).await.unwrap_or(0);
                    if r == 0 {
                        break;
                    }
                    seen += r;
                }
                let (status, payload) = if n == 1 {
                    (
                        "503 Service Unavailable",
                        serde_json::json!({"error": "busy"}),
                    )
                } else {
                    (
                        "200 OK",
                        serde_json::json!({
                            "answers": {"q1": {"type": "choice", "choice": "A",
                                "probabilities": {"A": 0.8, "B": 0.2}}},
                        }),
                    )
                };
                let text = payload.to_string();
                let reply = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                    text.len()
                );
                let _ = stream.write_all(reply.as_bytes()).await;
            });
        }
    });
    let audits = Arc::new(AtomicUsize::new(0));
    let audit_hits = Arc::clone(&audits);
    let transport = crate::decision::DecisionTransport::local_only()
        .with_allow_remote(true)
        .with_redact(crate::decision::anonymize_hook())
        .with_audit(Arc::new(move |_| {
            audit_hits.fetch_add(1, Ordering::SeqCst);
        }));
    let backend = SystemOneBackend::new(format!("http://[::ffff:127.0.0.1]:{port}"), transport);
    let decision = backend
        .decide(choice_request("A", "B"))
        .await
        .expect("retry succeeds");
    assert_eq!(decision.label, "A");
    assert_eq!(attempts.load(Ordering::SeqCst), 2, "one retry after 503");
    assert_eq!(
        audits.load(Ordering::SeqCst),
        2,
        "each attempt audits when remote"
    );
    assert!(decision.request_bytes.is_some_and(|n| n > 0));
    assert!(decision.response_bytes.is_some_and(|n| n > 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hard_reject_never_retries() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let attempts = Arc::new(AtomicUsize::new(0));
    let server_attempts = Arc::clone(&attempts);
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            server_attempts.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = vec![0u8; 4096];
                let _ = stream.read(&mut buf).await;
                let text = serde_json::json!({"error": "bad"}).to_string();
                let reply = format!(
                    "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                    text.len()
                );
                let _ = stream.write_all(reply.as_bytes()).await;
            });
        }
    });
    let backend = SystemOneBackend::new(
        format!("http://127.0.0.1:{port}"),
        crate::decision::DecisionTransport::local_only(),
    );
    let err = backend
        .decide(choice_request("A", "B"))
        .await
        .expect_err("400 rejects");
    assert!(matches!(err, DecisionError::Rejected(_)));
    assert_eq!(attempts.load(Ordering::SeqCst), 1, "no retry on 400");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shared_transport_redacts_state_exactly_once() {
    use std::sync::Arc;
    use std::sync::Mutex;
    // Capturing loopback server: records the raw POST body for layer
    // counting, then answers the single choice question.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let server_seen = Arc::clone(&seen);
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let seen = Arc::clone(&server_seen);
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = vec![0u8; 65536];
                let mut len = 0usize;
                let header_end = loop {
                    let r = stream.read(&mut buf[len..]).await.unwrap_or(0);
                    if r == 0 {
                        break len;
                    }
                    len += r;
                    if let Some(end) = buf[..len]
                        .windows(4)
                        .position(|w| w == b"\r\n\r\n")
                        .map(|i| i + 4)
                    {
                        break end;
                    }
                };
                let content_len = String::from_utf8_lossy(&buf[..header_end])
                    .lines()
                    .find_map(|l| {
                        l.trim()
                            .to_lowercase()
                            .strip_prefix("content-length:")
                            .and_then(|v| v.trim().parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                let mut body = buf[header_end..len].to_vec();
                while body.len() < content_len {
                    let mut chunk = vec![0u8; 8192];
                    let r = stream.read(&mut chunk).await.unwrap_or(0);
                    if r == 0 {
                        break;
                    }
                    body.extend_from_slice(&chunk[..r]);
                }
                seen.lock()
                    .expect("seen")
                    .push(String::from_utf8_lossy(&body).to_string());
                let payload = serde_json::json!({
                    "answers": {"q1": {"type": "choice", "choice": "A",
                        "probabilities": {"A": 0.8, "B": 0.2}}},
                });
                let text = payload.to_string();
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                    text.len()
                );
                let _ = stream.write_all(reply.as_bytes()).await;
            });
        }
    });
    // Non-idempotent layering hook: every application wraps the text, so
    // the wire state names the exact redaction count.
    let hook: crate::decision::RedactHook = Arc::new(|text: &str| {
        if text.contains("SENSITIVE") {
            format!("<r>{text}")
        } else {
            text.to_string()
        }
    });
    let transport = crate::decision::DecisionTransport::local_only().with_redact(hook);
    let backend = Arc::new(SystemOneBackend::new(
        format!("http://127.0.0.1:{port}"),
        transport.clone(),
    ));
    let client =
        crate::client::LlmClient::deciding_with_transport("unused", "m", transport, backend);
    let spec = crate::decision::QuestionSpec::new()
        .id("q".to_string())
        .version(1)
        .kind("choice".to_string())
        .prompt_template("Pick.".to_string())
        .options_csv("A,B".to_string())
        .act_threshold(0.9)
        .review_threshold(0.7)
        .timeout_ms(5000)
        .cacheable(false)
        .build();
    let question = crate::decision::Question {
        spec: &spec,
        state: "SENSITIVE-STATE",
        question: "Which?",
    };
    let decision = client.decide_async(&question).await.expect("decide");
    assert_eq!(decision.label, "A");
    let seen = seen.lock().expect("seen");
    assert_eq!(seen.len(), 1, "one POST");
    let body: serde_json::Value = serde_json::from_str(&seen[0]).expect("wire json");
    let state = body.get("state").and_then(|v| v.as_str()).unwrap_or("");
    assert_eq!(
        state, "<r>SENSITIVE-STATE",
        "exactly one redaction layer, got {state:?}"
    );
    assert!(decision.request_bytes.is_some_and(|n| n > 0));
    assert!(decision.response_bytes.is_some_and(|n| n > 0));
}

fn choice_spec() -> crate::decision::QuestionSpec {
    crate::decision::QuestionSpec::new()
        .id("recall.relevance".to_string())
        .version(1)
        .kind("choice".to_string())
        .prompt_template("Pick the relevant label.".to_string())
        .options_csv("Yes,No".to_string())
        .act_threshold(0.9)
        .review_threshold(0.7)
        .timeout_ms(2000)
        .cacheable(false)
        .build()
}

fn choice_answer_yes() -> serde_json::Value {
    serde_json::json!({
        "model": "decision",
        "answers": {
            "q1": {"type": "choice", "choice": "Yes",
                   "probabilities": {"Yes": 0.8, "No": 0.2}, "confidence": 0.8}
        },
        "usage": {"input_tokens": 3, "output_tokens": 0}
    })
}

/// PII carried in `question` reaches the native wire through
/// `instructions` (template + question): a shared-transport
/// `LlmClient::deciding_with_transport` flow must scrub it there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deciding_with_transport_redacts_instructions_on_wire() {
    use crate::client::LlmClient;
    use crate::decision::{DecisionTransport, Question, anonymize_hook};
    use std::sync::Arc;
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method("POST")
            .path("/v1/systemone")
            .body_contains("[IP_ADDRESS]");
        then.status(200).json_body(choice_answer_yes());
    });
    let transport = DecisionTransport::local_only().with_redact(anonymize_hook());
    let backend = Arc::new(SystemOneBackend::new(server.base_url(), transport.clone()));
    let client =
        LlmClient::deciding_with_transport(&server.base_url(), "decision", transport, backend);
    let spec = choice_spec();
    let question = Question {
        spec: &spec,
        state: "session",
        question: "is 10.9.8.7 relevant?",
    };
    let decision = client.decide_async(&question).await.expect("decide");
    assert_eq!(decision.label, "Yes");
    // Unredacted PII would miss the marker mock and fail the POST.
    mock.assert_hits(1);
}

/// A hookless `Decider` (`LlmClient::deciding`) wrapping a
/// `SystemOneBackend` with a configured hook must still run the backend's
/// redaction: no unconditional flag may disable it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hookless_decider_still_runs_backend_redaction() {
    use crate::client::LlmClient;
    use crate::decision::{DecisionTransport, Question, anonymize_hook};
    use std::sync::Arc;
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method("POST")
            .path("/v1/systemone")
            .body_contains("[IP_ADDRESS]");
        then.status(200).json_body(choice_answer_yes());
    });
    let transport = DecisionTransport::local_only().with_redact(anonymize_hook());
    let backend = Arc::new(SystemOneBackend::new(server.base_url(), transport));
    let client = LlmClient::deciding(&server.base_url(), "decision", backend);
    let spec = choice_spec();
    let question = Question {
        spec: &spec,
        state: "session",
        question: "is 10.9.8.7 relevant?",
    };
    let decision = client.decide_async(&question).await.expect("decide");
    assert_eq!(decision.label, "Yes");
    mock.assert_hits(1);
}

/// An unreachable endpoint is `Unavailable`, never a hijack-positive
/// probe: transport failure must not read as reasoning hijack.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn probe_unreachable_is_unavailable_never_hijack() {
    use crate::decision::DecideBackend;
    let backend = SystemOneBackend::new(
        "http://127.0.0.1:9",
        crate::decision::DecisionTransport::local_only(),
    );
    let error = DecideBackend::probe(&backend, "decision")
        .await
        .expect_err("unreachable endpoint must not probe Ok");
    assert!(
        matches!(error, DecisionError::Unavailable(_)),
        "unreachable maps to Unavailable, got {error:?}"
    );
}

/// A remote `SystemOneBackend` behind `Decider::probe_decision_support`
/// audits exactly once: the Decider delegates to `backend.probe` without a
/// pre-check audit, and the backend's single successful POST audits once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn probe_with_remote_backend_audits_exactly_once() {
    use crate::client::LlmClient;
    use crate::decision::DecisionTransport;
    use std::sync::{Arc, Mutex};
    let server = httpmock::MockServer::start();
    let port = server
        .base_url()
        .rsplit(':')
        .next()
        .expect("port")
        .to_string();
    // Remote URL routing to the loopback mock: `localhost.` (trailing dot)
    // is not exact-loopback under the decision boundary, but resolves to
    // 127.0.0.1 — so the send is remote-gated yet hermetic.
    let remote_base = format!("http://localhost.:{port}");
    let mock = server.mock(|when, then| {
        when.method("POST").path("/v1/systemone");
        then.status(501).json_body(serde_json::json!({}));
    });
    let audits = Arc::new(Mutex::new(0usize));
    let audits_sink = Arc::clone(&audits);
    let transport = DecisionTransport::local_only()
        .with_allow_remote(true)
        .with_redact(crate::decision::anonymize_hook())
        .with_audit(Arc::new(move |_| {
            *audits_sink.lock().expect("audits") += 1;
        }));
    let backend = Arc::new(SystemOneBackend::new(
        remote_base.clone(),
        transport.clone(),
    ));
    let mut client = LlmClient::new(&remote_base, "decision");
    client.decider.decision_transport = transport;
    client.decider.decide_backend = Some(backend);
    let probe = client
        .probe_decision_support()
        .await
        .expect("501 probes Unsupported, not an error");
    assert!(!probe.logprobs, "501 carries no logprobs");
    mock.assert_hits(1);
    assert_eq!(
        *audits.lock().expect("audits"),
        1,
        "exactly one audit: no pre-check audit plus one backend POST audit"
    );
}
