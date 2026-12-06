//! Native `/v1/systemone` transport tests.

use crate::decision::{
    DecideBackend, DecideRequest, DecisionError, DecisionKind, DecisionOption, SystemOneBackend,
    SystemOneSupport, batch_body, decision_from_answer,
};

fn choice_request(label_a: &str, label_b: &str) -> DecideRequest {
    DecideRequest {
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
