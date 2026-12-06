//! Bulk helpers tests (tests-first).

use fluent_llm::client::LlmClient;
use fluent_llm::decision::{
    BulkAdmission, BulkPool, DecidePool, Decision, Question, QuestionSpec, bulk_filter,
    bulk_rerank, bulk_route, decide_all, decide_bulk,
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

fn canned(label: &str, confidence: f64) -> Decision {
    // Genuine top-1 confidence: the label holds `confidence` only when it is
    // the majority; the low case below inverts so top-1 stays low.
    let (top, top_p, rest_p) = if confidence >= 0.5 {
        (label.to_string(), confidence, 1.0 - confidence)
    } else {
        ("other".to_string(), 1.0 - confidence, confidence)
    };
    let other_label = if top == label {
        "other".to_string()
    } else {
        label.to_string()
    };
    Decision::from_distribution(
        label,
        vec![(top, top_p), (other_label, rest_p)],
        "m".to_string(),
        1,
        5,
        false,
    )
    .expect("canned")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn order_preserved_under_shuffled_completion() {
    let server = httpmock::MockServer::start();
    // Slowest first: completion order differs from submission order.
    for (q, top, options, delay) in [
        ("qq-0", "B", vec!["A", "B"], 150),
        ("qq-1", "D", vec!["C", "D"], 50),
        ("qq-2", "F", vec!["E", "F"], 0),
    ] {
        server.mock(|when, then| {
            when.method("POST")
                .path("/v1/chat/completions")
                .body_contains(q);
            then.status(200)
                .delay(std::time::Duration::from_millis(delay))
                .json_body(choice_body(top, &options));
        });
    }
    let client = LlmClient::new(&server.base_url(), "m");
    let specs = [spec("q0", "A,B"), spec("q1", "C,D"), spec("q2", "E,F")];
    let questions = [
        Question {
            spec: &specs[0],
            state: "shared state",
            question: "qq-0?",
        },
        Question {
            spec: &specs[1],
            state: "shared state",
            question: "qq-1?",
        },
        Question {
            spec: &specs[2],
            state: "shared state",
            question: "qq-2?",
        },
    ];
    let out = decide_all(&client, &questions, 4, 16, None).await;
    assert_eq!(out.len(), 3);
    let labels: Vec<String> = out.into_iter().map(|r| r.expect("decide").label).collect();
    assert_eq!(labels, vec!["B", "D", "F"]);
}

/// A caller-owned pool preserves input order across consecutive calls:
/// the same pool serves twice with no rebuild and identical ordering.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn borrowed_pool_preserves_order_across_calls() {
    let server = httpmock::MockServer::start();
    for (q, top, options, delay) in [
        ("qq-0", "B", vec!["A", "B"], 150),
        ("qq-1", "D", vec!["C", "D"], 50),
        ("qq-2", "F", vec!["E", "F"], 0),
    ] {
        server.mock(|when, then| {
            when.method("POST")
                .path("/v1/chat/completions")
                .body_contains(q);
            then.status(200)
                .delay(std::time::Duration::from_millis(delay))
                .json_body(choice_body(top, &options));
        });
    }
    let client = LlmClient::new(&server.base_url(), "m");
    let pool = DecidePool::new(fluent_concurrency::tokio_runtime(), &client, 4, 16);
    assert_eq!(pool.worker_count(), 4);
    let specs = [spec("q0", "A,B"), spec("q1", "C,D"), spec("q2", "E,F")];
    for _ in 0..2 {
        let questions = [
            Question {
                spec: &specs[0],
                state: "shared state",
                question: "qq-0?",
            },
            Question {
                spec: &specs[1],
                state: "shared state",
                question: "qq-1?",
            },
            Question {
                spec: &specs[2],
                state: "shared state",
                question: "qq-2?",
            },
        ];
        let out = decide_bulk(
            &client,
            &questions,
            BulkPool::Borrowed(&pool),
            BulkAdmission::FailFast,
            None,
            None,
        )
        .await;
        assert_eq!(out.len(), 3);
        let labels: Vec<String> = out.into_iter().map(|r| r.expect("decide").label).collect();
        assert_eq!(labels, vec!["B", "D", "F"]);
        assert_eq!(pool.worker_count(), 4, "one pool serves every call");
    }
    pool.shutdown().await;
}

/// One pool serves many sequential calls: worker count stays stable and
/// every call resolves, with no per-call pool construction.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn borrowed_pool_serves_many_calls_without_rebuild() {
    let server = httpmock::MockServer::start();
    server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(200).json_body(choice_body("B", &["A", "B"]));
    });
    let client = LlmClient::new(&server.base_url(), "m");
    let pool = DecidePool::new(fluent_concurrency::tokio_runtime(), &client, 2, 8);
    let specs = [spec("q0", "A,B")];
    for _ in 0..5 {
        let questions = [Question {
            spec: &specs[0],
            state: "st",
            question: "q?",
        }];
        let out = decide_bulk(
            &client,
            &questions,
            BulkPool::Borrowed(&pool),
            BulkAdmission::FailFast,
            None,
            None,
        )
        .await;
        assert_eq!(out.len(), 1);
        assert_eq!(out.into_iter().next().unwrap().expect("decide").label, "B");
        assert_eq!(pool.worker_count(), 2, "worker count stable across calls");
    }
    pool.shutdown().await;
}

/// An abort firing mid-flight through a borrowed pool surfaces as an
/// unavailable verdict, freeing the worker slot like the ephemeral path.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn borrowed_pool_abort_propagates_canceled() {
    let server = httpmock::MockServer::start();
    server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(200)
            .delay(std::time::Duration::from_millis(300))
            .json_body(choice_body("B", &["A", "B"]));
    });
    let client = LlmClient::new(&server.base_url(), "m");
    let pool = DecidePool::new(fluent_concurrency::tokio_runtime(), &client, 2, 8);
    let specs = [spec("q0", "A,B")];
    let questions = [Question {
        spec: &specs[0],
        state: "st",
        question: "q?",
    }];
    let abort = fluent_concurrency::stream::StreamAbort::new();
    let canceller = abort.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        canceller.cancel();
    });
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        decide_bulk(
            &client,
            &questions,
            BulkPool::Borrowed(&pool),
            BulkAdmission::FailFast,
            None,
            Some(abort),
        ),
    )
    .await
    .expect("aborted fan-out must resolve");
    assert_eq!(out.len(), 1);
    let err = out.into_iter().next().unwrap().expect_err("canceled");
    assert!(err.is_unavailable());
    pool.shutdown().await;
}

/// Pool saturation is backpressure only: a contended pool (one worker
/// for every job) returns the same ordered verdicts as an uncontended
/// pool — only scheduling changes, never the decision.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn saturated_pool_matches_uncontended_verdicts() {
    let server = httpmock::MockServer::start();
    server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(200).json_body(choice_body("B", &["A", "B"]));
    });
    let client = LlmClient::new(&server.base_url(), "m");
    let specs: Vec<_> = (0..8).map(|i| spec(&format!("q{i}"), "A,B")).collect();
    let questions: Vec<_> = specs
        .iter()
        .enumerate()
        .map(|(i, s)| Question {
            spec: s,
            state: "st",
            question: if i % 2 == 0 { "qq-0?" } else { "qq-1?" },
        })
        .collect();
    let labels = |out: Vec<Result<Decision, _>>| {
        out.into_iter()
            .map(|r| r.expect("decide").label)
            .collect::<Vec<_>>()
    };
    let roomy = DecidePool::new(fluent_concurrency::tokio_runtime(), &client, 8, 16);
    let calm = labels(
        decide_bulk(
            &client,
            &questions,
            BulkPool::Borrowed(&roomy),
            BulkAdmission::FailFast,
            None,
            None,
        )
        .await,
    );
    assert_eq!(calm, vec!["B"; 8]);
    roomy.shutdown().await;
    let tight = DecidePool::new(fluent_concurrency::tokio_runtime(), &client, 1, 8);
    let loaded = labels(
        decide_bulk(
            &client,
            &questions,
            BulkPool::Borrowed(&tight),
            BulkAdmission::FailFast,
            None,
            None,
        )
        .await,
    );
    assert_eq!(loaded, calm, "saturation must not change verdicts");
    tight.shutdown().await;
}

/// The ephemeral entry point keeps building, using, and shutting down
/// its own pool, matching the borrowed pool outcome-for-outcome.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ephemeral_decide_all_matches_borrowed_pool() {
    let server = httpmock::MockServer::start();
    server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(200).json_body(choice_body("B", &["A", "B"]));
    });
    let client = LlmClient::new(&server.base_url(), "m");
    let specs = [spec("q0", "A,B"), spec("q1", "A,B")];
    let questions = [
        Question {
            spec: &specs[0],
            state: "st",
            question: "qq-0?",
        },
        Question {
            spec: &specs[1],
            state: "st",
            question: "qq-1?",
        },
    ];
    let expected: Vec<String> = decide_all(&client, &questions, 2, 8, None)
        .await
        .into_iter()
        .map(|r| r.expect("decide").label)
        .collect();
    let pool = DecidePool::new(fluent_concurrency::tokio_runtime(), &client, 2, 8);
    let got: Vec<String> = decide_bulk(
        &client,
        &questions,
        BulkPool::Borrowed(&pool),
        BulkAdmission::FailFast,
        None,
        None,
    )
    .await
    .into_iter()
    .map(|r| r.expect("decide").label)
    .collect();
    assert_eq!(got, expected);
    pool.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn abort_cancels_in_flight() {
    let server = httpmock::MockServer::start();
    server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(200)
            .delay(std::time::Duration::from_millis(300))
            .json_body(choice_body("B", &["A", "B"]));
    });
    let client = LlmClient::new(&server.base_url(), "m");
    let specs = [spec("q0", "A,B")];
    let questions = [Question {
        spec: &specs[0],
        state: "st",
        question: "q?",
    }];
    let abort = fluent_concurrency::stream::StreamAbort::new();
    abort.cancel();
    let out = decide_all(&client, &questions, 2, 8, Some(abort)).await;
    assert_eq!(out.len(), 1);
    let err = out.into_iter().next().unwrap().expect_err("canceled");
    assert!(err.is_unavailable());
}

#[test]
fn shared_prefix_golden() {
    // One shared state, N questions: every render carries the identical
    // state prefix (prefix-cache reuse), each ending with its own question.
    let specs = [spec("q0", "A,B"), spec("q1", "C,D")];
    let questions = [
        Question {
            spec: &specs[0],
            state: "SHARED-STATE",
            question: "first?",
        },
        Question {
            spec: &specs[1],
            state: "SHARED-STATE",
            question: "second?",
        },
    ];
    let rendered: Vec<String> = questions.iter().map(Question::render).collect();
    for r in &rendered {
        assert!(r.starts_with("SHARED-STATE"));
    }
    assert!(rendered[0].ends_with("first?"));
    assert!(rendered[1].ends_with("second?"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_spec_never_sends() {
    use fluent_wvr::WvrFieldAccess;
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(200).json_body(choice_body("B", &["A", "B"]));
    });
    let client = LlmClient::new(&server.base_url(), "m");
    // Unknown kind smuggled past the builder via runtime field access.
    let mut bad_kind = spec("bad", "A,B");
    bad_kind.set_field("kind", "nonsense").expect("set kind");
    // Cross-field breakage the derive cannot see: act below review.
    let mut bad_thresholds = spec("bad", "A,B");
    bad_thresholds
        .set_field("act_threshold", "0.5")
        .expect("set act");
    bad_thresholds
        .set_field("review_threshold", "0.8")
        .expect("set review");
    for bad in [&bad_kind, &bad_thresholds] {
        let questions = [Question {
            spec: bad,
            state: "st",
            question: "q?",
        }];
        let out = decide_all(&client, &questions, 2, 8, None).await;
        assert_eq!(out.len(), 1);
        let err = out.into_iter().next().unwrap().expect_err("invalid spec");
        assert!(matches!(
            err,
            fluent_llm::decision::DecisionError::Rejected(_)
        ));
    }
    mock.assert_hits(0);
}

#[test]
fn filter_route_fail_closed_on_invalid_thresholds() {
    use fluent_wvr::WvrFieldAccess;
    let mut bad = spec("bad", "A,B");
    bad.set_field("act_threshold", "0.5").expect("set act");
    bad.set_field("review_threshold", "0.8")
        .expect("set review");
    let decisions = vec![
        Decision::from_distribution(
            "A",
            vec![("A".to_string(), 0.99), ("B".to_string(), 0.01)],
            "m".to_string(),
            1,
            0,
            false,
        )
        .expect("canned"),
    ];
    assert!(bulk_filter(&bad, &decisions).is_empty(), "expected empty");
    assert!(bulk_route(&bad, &decisions).is_none());
}

#[test]
fn filter_rerank_route_are_pure_post_processors() {
    let specs = [spec("q0", "A,B")];
    let decisions = vec![canned("A", 0.95), canned("B", 0.8), canned("A", 0.6)];
    let kept = bulk_filter(&specs[0], &decisions);
    assert_eq!(kept, vec![0, 1]);
    let ranked = bulk_rerank(&decisions);
    assert_eq!(ranked, vec![0, 1, 2]);
    let best = bulk_route(&specs[0], &decisions).expect("route");
    assert_eq!(best.0, 0);
    let low = vec![canned("A", 0.6)];
    assert!(bulk_route(&specs[0], &low).is_none());
}

#[test]
fn rotation_aggregation_merges_masses_by_label() {
    use fluent_llm::decision::{aggregate_rotations, rotation_agreement};
    let mk = |label: &str, top: f64| {
        Decision::from_distribution(
            label,
            vec![(label.to_string(), top), ("other".to_string(), 1.0 - top)],
            "m".to_string(),
            1,
            0,
            false,
        )
        .expect("canned")
    };
    // Same label across rotations strengthens; agreement holds.
    let same = vec![mk("A", 0.7), mk("A", 0.8)];
    let merged = aggregate_rotations(&same).expect("merge");
    assert_eq!(merged.label, "A");
    assert!(rotation_agreement(&same));
    // Split rotations disagree and stay review-grade, never silently won.
    let split = vec![mk("A", 0.9), mk("B", 0.9)];
    assert!(!rotation_agreement(&split));
    let merged = aggregate_rotations(&split).expect("merge");
    assert!(merged.confidence < 0.9, "split must not stay extreme");
    // Any degraded input degrades the aggregate (fail-closed evidence).
    let mut bad = mk("A", 0.7);
    bad.degraded = true;
    assert!(
        aggregate_rotations(&[mk("A", 0.8), bad])
            .expect("merge")
            .degraded
    );
    assert!(aggregate_rotations(&[]).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn aggregated_choice_fans_rotations_and_merges() {
    use fluent_llm::decision::{ScriptedDecideBackend, decide_aggregated};
    use std::sync::Arc;
    let mk = |top: f64| {
        Decision::from_distribution(
            "A",
            vec![("A".to_string(), top), ("B".to_string(), 1.0 - top)],
            "stub".to_string(),
            1,
            0,
            false,
        )
        .expect("canned")
    };
    let backend = Arc::new(ScriptedDecideBackend::new(vec![
        Ok(mk(0.7)),
        Ok(mk(0.8)),
        Ok(mk(0.75)),
    ]));
    let mut client = LlmClient::new("http://127.0.0.1:9", "stub");
    client.decider.decide_backend = Some(backend.clone());
    let mut rotated = spec("q0", "A,B,C");
    rotated.rotation = "rotate".to_string();
    let merged = decide_aggregated(&client, &rotated, "st", "qq?", 3, 7, None)
        .await
        .expect("aggregate");
    assert_eq!(merged.label, "A");
    // Three sends, three distinct option orders.
    let prompts = backend.prompts();
    assert_eq!(prompts.len(), 3);
    let orders: Vec<String> = prompts
        .iter()
        .map(|p| {
            p.lines()
                .find(|l| l.starts_with("Options: "))
                .unwrap_or("")
                .to_string()
        })
        .collect();
    assert_ne!(orders[0], orders[1]);
    assert_ne!(orders[1], orders[2]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hierarchical_route_tournaments_large_sets() {
    use fluent_llm::decision::{ScriptedDecideBackend, route_hierarchical};
    use std::sync::Arc;
    let win = |label: &str, others: &[&str]| {
        let mut dist = vec![(label.to_string(), 0.9)];
        for o in others {
            dist.push((o.to_string(), 0.1 / others.len() as f64));
        }
        Decision::from_distribution(label, dist, "stub".to_string(), 1, 0, false).expect("canned")
    };
    let backend = Arc::new(ScriptedDecideBackend::new(vec![
        Ok(win("O3", &["O0", "O1"])),
        Ok(win("O11", &["O10"])),
        Ok(win("O11", &["O3"])),
    ]));
    let mut client = LlmClient::new("http://127.0.0.1:9", "stub");
    client.decider.decide_backend = Some(backend.clone());
    let mut big = spec("big", "A,B");
    big.options_csv = (0..12)
        .map(|i| format!("O{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let winner = route_hierarchical(&client, &big, "st", "qq?", None)
        .await
        .expect("tournament");
    assert_eq!(winner.label, "O11");
    assert_eq!(backend.prompts().len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hierarchical_tournament_carries_descriptions() {
    use fluent_llm::decision::{ScriptedDecideBackend, route_hierarchical};
    use std::sync::Arc;
    let win = |label: &str, others: &[&str]| {
        let mut dist = vec![(label.to_string(), 0.9)];
        for o in others {
            dist.push((o.to_string(), 0.1 / others.len() as f64));
        }
        Decision::from_distribution(label, dist, "stub".to_string(), 1, 0, false).expect("canned")
    };
    let backend = Arc::new(ScriptedDecideBackend::new(vec![
        Ok(win("O3", &["O0", "O1"])),
        Ok(win("O10", &["O3"])),
    ]));
    let mut client = LlmClient::new("http://127.0.0.1:9", "stub");
    client.decider.decide_backend = Some(backend.clone());
    let mut big = spec("big", "A,B");
    big.options_csv = (0..11)
        .map(|i| format!("O{i}"))
        .collect::<Vec<_>>()
        .join(",");
    big.descriptions_csv = (0..11)
        .map(|i| format!("desc {i}"))
        .collect::<Vec<_>>()
        .join(",");
    let winner = route_hierarchical(&client, &big, "st", "qq?", None)
        .await
        .expect("described tournament");
    assert_eq!(winner.label, "O10");
    let seen = backend.requests();
    // The trailing single-option chunk advances unopposed: two model
    // calls (first chunk, final), never a call to elect one candidate.
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].options.len(), 10);
    for option in &seen[0].options {
        assert!(!option.description.is_empty(), "chunk kept criteria");
    }
    // The final carries winner criteria end to end: O3 won the first
    // chunk with "desc 3", so it arrives described — never a bare label.
    let final_labels: Vec<(&str, &str)> = seen[1]
        .options
        .iter()
        .map(|o| (o.label.as_str(), o.description.as_str()))
        .collect();
    assert!(
        final_labels.iter().all(|(_, d)| !d.is_empty()),
        "final carries winner criteria: {final_labels:?}"
    );
    assert!(
        final_labels.contains(&("O3", "desc 3")),
        "winner keeps its chunk criteria: {final_labels:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pool_healthy_after_abort() {
    let server = httpmock::MockServer::start();
    server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(200)
            .delay(std::time::Duration::from_millis(200))
            .json_body(choice_body("B", &["A", "B"]));
    });
    let client = LlmClient::new(&server.base_url(), "m");
    let specs = [spec("q0", "A,B")];
    let questions = [Question {
        spec: &specs[0],
        state: "st",
        question: "q?",
    }];
    let abort = fluent_concurrency::stream::StreamAbort::new();
    abort.cancel();
    let cancelled = decide_all(&client, &questions, 2, 8, Some(abort)).await;
    assert!(cancelled.into_iter().next().unwrap().is_err());
    // A fresh pool per call: the next run is unaffected by the abort.
    let recovered = decide_all(&client, &questions, 2, 8, None).await;
    assert_eq!(
        recovered
            .into_iter()
            .next()
            .unwrap()
            .expect("healthy")
            .label,
        "B"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_call_helpers_cover_common_cases() {
    use fluent_llm::decision::{ScriptedDecideBackend, filter_noul, rank_score, route_choice};
    use std::sync::Arc;
    let yes = || {
        Decision::from_distribution(
            "Yes",
            vec![("Yes".to_string(), 0.97), ("No".to_string(), 0.03)],
            "stub".to_string(),
            1,
            0,
            false,
        )
        .expect("yes")
    };
    let backend = Arc::new(ScriptedDecideBackend::new(vec![
        Ok(yes()),
        Ok(yes()),
        Ok(Decision::from_distribution(
            "B",
            vec![("B".to_string(), 0.9), ("A".to_string(), 0.1)],
            "stub".to_string(),
            1,
            0,
            false,
        )
        .expect("choice")),
        Ok(Decision::from_distribution(
            "4",
            vec![
                ("1".to_string(), 0.02),
                ("2".to_string(), 0.03),
                ("3".to_string(), 0.10),
                ("4".to_string(), 0.80),
                ("5".to_string(), 0.05),
            ],
            "stub".to_string(),
            1,
            0,
            false,
        )
        .expect("score")),
        Ok(Decision::from_distribution(
            "2",
            vec![
                ("1".to_string(), 0.10),
                ("2".to_string(), 0.70),
                ("3".to_string(), 0.10),
                ("4".to_string(), 0.05),
                ("5".to_string(), 0.05),
            ],
            "stub".to_string(),
            1,
            0,
            false,
        )
        .expect("score")),
    ]));
    let mut client = LlmClient::new("http://127.0.0.1:9", "stub");
    client.decider.decide_backend = Some(backend);
    let mut noul = spec("noul", "Yes,No");
    noul.kind = "noul".to_string();
    let kept = filter_noul(
        &client,
        &noul,
        "water is wet; fire is cold",
        &["water is wet".to_string(), "fire is cold".to_string()],
        None,
    )
    .await;
    assert_eq!(kept.len(), 2);
    let choice = route_choice(&client, &spec("c", "A,B"), "st", "qq?", None)
        .await
        .expect("route");
    assert_eq!(choice, "B");
    let mut scale = spec("s", "1,2,3,4,5");
    scale.kind = "score".to_string();
    let ranked = rank_score(
        &client,
        &scale,
        "st",
        &["first".to_string(), "second".to_string()],
        None,
    )
    .await
    .expect("rank");
    assert_eq!(ranked.len(), 2);
    assert_eq!(ranked[0].0, 0, "higher expected value ranks first");
    assert!(ranked[0].1 > ranked[1].1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mixed_valid_and_invalid_preserve_positions() {
    use fluent_wvr::WvrFieldAccess;
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(200).json_body(choice_body("B", &["A", "B"]));
    });
    let client = LlmClient::new(&server.base_url(), "m");
    let good0 = spec("good-0", "A,B");
    let mut bad = spec("bad", "A,B");
    bad.set_field("kind", "nonsense").expect("set kind");
    let good2 = spec("good-2", "A,B");
    let questions = [
        Question {
            spec: &good0,
            state: "st",
            question: "q0?",
        },
        Question {
            spec: &bad,
            state: "st",
            question: "q1?",
        },
        Question {
            spec: &good2,
            state: "st",
            question: "q2?",
        },
    ];
    let mut out = decide_all(&client, &questions, 4, 16, None).await;
    assert_eq!(out.len(), 3);
    let last = out.pop().expect("three slots").expect("index 2 decides");
    let middle = out.pop().expect("two slots").expect_err("index 1 rejected");
    let first = out.pop().expect("one slot").expect("index 0 decides");
    assert_eq!(first.label, "B");
    assert_eq!(last.label, "B");
    assert!(
        matches!(middle, fluent_llm::decision::DecisionError::Rejected(_)),
        "invalid spec is a per-index rejection, got {middle:?}"
    );
    mock.assert_hits(2);
}

/// Empty input sends nothing and returns empty: zero sends for empty.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn empty_input_sends_nothing() {
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(200).json_body(choice_body("B", &["A", "B"]));
    });
    let client = LlmClient::new(&server.base_url(), "m");
    let out = decide_all(&client, &[], 2, 8, None).await;
    assert!(out.is_empty());
    mock.assert_hits(0);
    let out = client.decide_batch_requests(Vec::new(), None).await;
    assert!(out.is_empty());
    mock.assert_hits(0);
}

/// Wholly invalid input sends nothing: every slot is a per-index
/// `Rejected`, never a send.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wholly_invalid_input_sends_nothing() {
    use fluent_wvr::WvrFieldAccess;
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method("POST").path("/v1/chat/completions");
        then.status(200).json_body(choice_body("B", &["A", "B"]));
    });
    let client = LlmClient::new(&server.base_url(), "m");
    let mut bad0 = spec("bad-0", "A,B");
    bad0.set_field("kind", "nonsense").expect("set kind");
    let mut bad1 = spec("bad-1", "A,B");
    bad1.set_field("kind", "nonsense").expect("set kind");
    let questions = [
        Question {
            spec: &bad0,
            state: "st",
            question: "q0?",
        },
        Question {
            spec: &bad1,
            state: "st",
            question: "q1?",
        },
    ];
    let out = decide_all(&client, &questions, 2, 8, None).await;
    assert_eq!(out.len(), 2);
    for slot in &out {
        assert!(
            matches!(slot, Err(fluent_llm::decision::DecisionError::Rejected(_))),
            "wholly invalid is per-index Rejected: {slot:?}"
        );
    }
    mock.assert_hits(0);
}

/// The pool sends what was rendered: the owned request carries its model
/// (and state/question) through scheduling instead of the pool's client
/// being reconstructed around it. A pool bound to a different model must
/// not silently send under the wrong attribution.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pool_client_mismatch_fails_closed_without_sending() {
    let server = httpmock::MockServer::start();
    let render_hits = server.mock(|when, then| {
        when.method("POST")
            .path("/v1/chat/completions")
            .body_contains("render-model");
        then.status(200).json_body(choice_body("B", &["A", "B"]));
    });
    let send_hits = server.mock(|when, then| {
        when.method("POST")
            .path("/v1/chat/completions")
            .body_contains("send-model");
        then.status(200).json_body(choice_body("B", &["A", "B"]));
    });
    let render_client = LlmClient::new(&server.base_url(), "render-model");
    let send_client = LlmClient::new(&server.base_url(), "send-model");
    let pool = DecidePool::new(fluent_concurrency::tokio_runtime(), &send_client, 2, 8);
    let s = spec("q0", "A,B");
    let questions = [Question {
        spec: &s,
        state: "st",
        question: "q?",
    }];
    let out = fluent_llm::decision::decide_bulk(
        &render_client,
        &questions,
        fluent_llm::decision::BulkPool::Borrowed(&pool),
        fluent_llm::decision::BulkAdmission::FailFast,
        None,
        None,
    )
    .await;
    pool.shutdown().await;
    assert_eq!(out.len(), 1);
    assert!(
        matches!(
            out[0],
            Err(fluent_llm::decision::DecisionError::Rejected(_))
        ),
        "mismatched pool/client must fail closed, got {:?}",
        out[0]
    );
    assert_eq!(render_hits.hits(), 0, "mismatch must not send at all");
    assert_eq!(send_hits.hits(), 0, "wrong-model send is the bug");
}

/// Hermetic workload cost lock: a 12-option tournament (10+2 chunks,
/// then the final) plus a 2-rotation aggregate costs exactly 5 model
/// calls on this fixed workload, and a rule-hit ladder costs zero.
/// Per-round call counts are asserted, not just totals: chunk rounds
/// fan out over `max(1)`-bounded pools with no hidden retries.
/// Reported end to end (not per-fixture): tournament 3, aggregate 2,
/// ladder-with-rule 0 — before/after deltas gate any promotion.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workload_model_call_budget_is_exact() {
    use fluent_llm::decision::{
        LadderInputs, ScriptedDecideBackend, decide, decide_aggregated, route_hierarchical,
    };
    use std::sync::Arc;
    let win = |label: &str| {
        Decision::from_distribution(
            label,
            vec![(label.to_string(), 0.9), ("other".to_string(), 0.1)],
            "stub".to_string(),
            1,
            0,
            false,
        )
        .expect("canned")
    };
    // Tournament script: chunk winners then final.
    let backend = Arc::new(ScriptedDecideBackend::new(vec![
        Ok(win("O3")),
        Ok(win("O11")),
        Ok(win("O11")),
        // Aggregate rotations.
        Ok(win("A")),
        Ok(win("A")),
    ]));
    let mut client = LlmClient::new("http://127.0.0.1:9", "stub");
    client.decider.decide_backend = Some(backend.clone());
    let mut big = spec("big", "A,B");
    big.options_csv = (0..12)
        .map(|i| format!("O{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let winner = route_hierarchical(&client, &big, "st", "qq?", None)
        .await
        .expect("tournament");
    assert_eq!(winner.label, "O11");
    assert_eq!(
        backend.prompts().len(),
        3,
        "tournament: two chunks plus final"
    );
    let rotated = spec("rot", "A,B");
    let merged = decide_aggregated(&client, &rotated, "st", "qq?", 2, 7, None)
        .await
        .expect("aggregate");
    assert_eq!(merged.label, "A");
    assert_eq!(backend.prompts().len(), 5, "plus two rotation sends");
    // Rule-hit ladder: zero model calls on top.
    let before = backend.prompts().len();
    let cache = fluent_llm::decision::DecisionCache::try_new(4).expect("cache");
    let breaker = fluent_llm::decision::DecisionBreaker::new(3, 60_000).expect("breaker");
    let out = decide(
        LadderInputs {
            rule: Some(win("RULE")),
            cache: &cache,
            key: "k".to_string(),
            cacheable: true,
            breaker: &breaker,
            transport: &fluent_llm::decision::DecisionTransport::local_only(),
            base_url: "http://127.0.0.1",
            model_name: "m",
            prompt: "hello".to_string(),
            fallback: win("FALLBACK"),
        },
        |_| async { Ok::<_, fluent_llm::decision::DecisionError>(win("MODEL")) },
    )
    .await
    .expect("ladder");
    assert_eq!(out.label, "RULE");
    assert_eq!(
        backend.prompts().len(),
        before,
        "rule hit constructs no model future"
    );
}

/// A requested Choice rotation changes actual backend option order:
/// the options vector rotates in the same permutation as the prompt
/// text, so native transports observe the rotated ballot (position
/// bias mitigation works there too). Score keeps declared order —
/// the ordinal moment runs over distribution order, so a shuffled
/// Score ballot would move the mean.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn choice_rotation_reorders_native_options_score_preserves() {
    use fluent_llm::decision::ScriptedDecideBackend;
    use std::sync::Arc;
    // Sweep seeds for one that actually rotates a 3-option ballot.
    let seed = (0..64u64)
        .find(|seed| {
            let probe = QuestionSpec::new()
                .id("p".to_string())
                .version(1)
                .kind("choice".to_string())
                .prompt_template("Pick.".to_string())
                .options_csv("A,B,C".to_string())
                .act_threshold(0.9)
                .review_threshold(0.7)
                .timeout_ms(1000)
                .cacheable(false)
                .rotation("rotate".to_string())
                .seed(*seed)
                .build();
            let rendered = Question {
                spec: &probe,
                state: "st",
                question: "qq?",
            }
            .render();
            !rendered.contains("Options: A,B,C")
        })
        .expect("some seed rotates");
    let mk = |kind: &str| {
        QuestionSpec::new()
            .id("q".to_string())
            .version(1)
            .kind(kind.to_string())
            .prompt_template("Pick.".to_string())
            .options_csv("A,B,C".to_string())
            .act_threshold(0.9)
            .review_threshold(0.7)
            .timeout_ms(1000)
            .cacheable(false)
            .rotation("rotate".to_string())
            .seed(seed)
            .build()
    };
    let backend = Arc::new(ScriptedDecideBackend::canned(canned("A", 0.9)));
    let mut client = LlmClient::new("http://127.0.0.1:9", "stub");
    client.decider.decide_backend = Some(backend.clone());
    let choice_spec = mk("choice");
    let choice_q = Question {
        spec: &choice_spec,
        state: "st",
        question: "qq?",
    };
    decide_all(&client, &[choice_q], 1, 2, None).await;
    let seen_choice: Vec<String> = backend.requests()[0]
        .options
        .iter()
        .map(|o| o.label.clone())
        .collect();
    assert_ne!(
        seen_choice,
        vec!["A".to_string(), "B".to_string(), "C".to_string()],
        "rotated Choice ballot reaches the backend rotated: {seen_choice:?}"
    );
    // Score keeps declared order on the same rotation.
    let backend = Arc::new(ScriptedDecideBackend::canned(canned("A", 0.9)));
    let mut client = LlmClient::new("http://127.0.0.1:9", "stub");
    client.decider.decide_backend = Some(backend.clone());
    let mut score_spec = mk("choice");
    score_spec.kind = "score".to_string();
    let score_q = Question {
        spec: &score_spec,
        state: "st",
        question: "qq?",
    };
    decide_all(&client, &[score_q], 1, 2, None).await;
    let seen_score: Vec<String> = backend.requests()[0]
        .options
        .iter()
        .map(|o| o.label.clone())
        .collect();
    assert_eq!(
        seen_score,
        vec!["A".to_string(), "B".to_string(), "C".to_string()],
        "Score rung order is semantic, never shuffled: {seen_score:?}"
    );
}

/// Rotated and unrotated specs with cross-shifted descriptions never
/// cross-hit: the key binds the rotated pairing, not the raw columns.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rotated_vs_unrotated_descriptions_never_cross_hit() {
    use fluent_llm::decision::{
        BulkAdmission, BulkCache, BulkPool, DecisionCache, Question, ScriptedDecideBackend,
        decide_bulk,
    };
    use std::sync::Arc;
    // Sweep a seed that actually rotates a 3-option ballot.
    let seed = (0..64u64)
        .find(|seed| {
            let probe = QuestionSpec::new()
                .id("p".to_string())
                .version(1)
                .kind("choice".to_string())
                .prompt_template("Pick.".to_string())
                .options_csv("A,B,C".to_string())
                .act_threshold(0.9)
                .review_threshold(0.7)
                .timeout_ms(1000)
                .cacheable(false)
                .rotation("rotate".to_string())
                .seed(*seed)
                .build();
            let rendered = Question {
                spec: &probe,
                state: "st",
                question: "qq?",
            }
            .render();
            !rendered.contains("Options: A,B,C")
        })
        .expect("some seed rotates");
    let rotated_spec = QuestionSpec::new()
        .id("q".to_string())
        .version(1)
        .kind("choice".to_string())
        .prompt_template("Pick.".to_string())
        .options_csv("A,B,C".to_string())
        .descriptions_csv("dA,dB,dC".to_string())
        .act_threshold(0.9)
        .review_threshold(0.7)
        .timeout_ms(1000)
        .cacheable(true)
        .rotation("rotate".to_string())
        .seed(seed)
        .build();
    // Learn the rotated layout from what the backend observes.
    let probe_backend = Arc::new(ScriptedDecideBackend::canned(canned("A", 0.9)));
    let mut probe_client = LlmClient::new("http://127.0.0.1:9", "stub");
    probe_client.decider.decide_backend = Some(probe_backend.clone());
    let probe_q = Question {
        spec: &rotated_spec,
        state: "st",
        question: "qq?",
    };
    decide_all(&probe_client, &[probe_q], 1, 2, None).await;
    let seen = &probe_backend.requests()[0];
    let rotated_labels: Vec<String> = seen.options.iter().map(|o| o.label.clone()).collect();
    let rotated_descs: Vec<String> = seen.options.iter().map(|o| o.description.clone()).collect();
    assert_ne!(rotated_labels, vec!["A", "B", "C"], "seed rotates");
    assert_eq!(rotated_descs.len(), 3);
    // Unrotated spec declaring the rotated labels with the UNROTATED
    // descriptions: same labels, shifted pairing — a different judgment.
    let plain_spec = QuestionSpec::new()
        .id("q".to_string())
        .version(1)
        .kind("choice".to_string())
        .prompt_template("Pick.".to_string())
        .options_csv(rotated_labels.join(","))
        .descriptions_csv("dA,dB,dC".to_string())
        .act_threshold(0.9)
        .review_threshold(0.7)
        .timeout_ms(1000)
        .cacheable(true)
        .rotation("none".to_string())
        .seed(seed)
        .build();
    let backend = Arc::new(ScriptedDecideBackend::canned(canned("A", 0.9)));
    let mut client = LlmClient::new("http://127.0.0.1:9", "stub");
    client.decider.decide_backend = Some(backend.clone());
    let cache = DecisionCache::try_new(16).expect("capacity");
    let rq = Question {
        spec: &rotated_spec,
        state: "st",
        question: "qq?",
    };
    let pq = Question {
        spec: &plain_spec,
        state: "st",
        question: "qq?",
    };
    let first = decide_bulk(
        &client,
        &[rq],
        BulkPool::Ephemeral {
            cap: 2,
            queue_capacity: 4,
        },
        BulkAdmission::FailFast,
        Some(BulkCache::new(&cache, None)),
        None,
    )
    .await;
    assert!(first[0].is_ok());
    assert!(!first[0].as_ref().expect("ok").cached);
    // Same labels, shifted descriptions: must miss, never cross-hit.
    let second = decide_bulk(
        &client,
        &[pq],
        BulkPool::Ephemeral {
            cap: 2,
            queue_capacity: 4,
        },
        BulkAdmission::FailFast,
        Some(BulkCache::new(&cache, None)),
        None,
    )
    .await;
    assert!(second[0].is_ok());
    assert!(
        !second[0].as_ref().expect("ok").cached,
        "shifted pairing must miss"
    );
    assert_eq!(cache.len(), 2, "distinct pairings hold distinct slots");
    // Repeats hit their own slots.
    let third = decide_bulk(
        &client,
        &[rq],
        BulkPool::Ephemeral {
            cap: 2,
            queue_capacity: 4,
        },
        BulkAdmission::FailFast,
        Some(BulkCache::new(&cache, None)),
        None,
    )
    .await;
    assert!(third[0].as_ref().expect("ok").cached);
}

/// Pool reuse fails closed on policy drift: redaction, remote gate,
/// audit, think, and extras all participate in the binding identity.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pool_matches_client_rejects_policy_drift() {
    use fluent_llm::decision::{DecidePool, DecisionTransport, anonymize_hook};
    let client = LlmClient::new("http://127.0.0.1:9", "m");
    let pool = DecidePool::new(fluent_concurrency::tokio_runtime(), &client, 2, 8);
    assert!(pool.matches_client(&client));
    // Redaction hook identity differs (distinct closures).
    let mut redacted = LlmClient::new("http://127.0.0.1:9", "m");
    redacted.decider.decision_transport =
        DecisionTransport::local_only().with_redact(anonymize_hook());
    assert!(!pool.matches_client(&redacted), "hook drift refuses");
    // Remote opt-in differs.
    let mut remote = LlmClient::new("http://127.0.0.1:9", "m");
    remote.decider.decision_transport = DecisionTransport::local_only().with_allow_remote(true);
    assert!(!pool.matches_client(&remote), "remote drift refuses");
    // Audit sink differs.
    let mut audited = LlmClient::new("http://127.0.0.1:9", "m");
    audited.decider.decision_transport =
        DecisionTransport::local_only().with_audit(std::sync::Arc::new(|_| {}));
    assert!(!pool.matches_client(&audited), "audit drift refuses");
    // Think flag differs (rebuilt core: the halves share one config).
    let thinky = LlmClient::with_config(
        fluent_llm::LlmConfig::new()
            .api_url("http://127.0.0.1:9".to_string())
            .model("m".to_string())
            .think(true)
            .build(),
    );
    assert!(!pool.matches_client(&thinky), "think drift refuses");
    // Extra body params differ.
    let mut extras_cfg = fluent_llm::LlmConfig::new()
        .api_url("http://127.0.0.1:9".to_string())
        .model("m".to_string())
        .build();
    extras_cfg.extra_body_params = Some(serde_json::json!({"temperature": 0.1}));
    let extras = LlmClient::with_config(extras_cfg);
    assert!(!pool.matches_client(&extras), "extras drift refuses");
    pool.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn duplicate_questions_share_one_backend_call() {
    use fluent_llm::decision::{
        BulkAdmission, BulkCache, BulkPool, Decision, DecisionCache, Question,
        ScriptedDecideBackend, decide_bulk,
    };
    use std::sync::Arc;
    let backend = Arc::new(ScriptedDecideBackend::canned(
        Decision::from_distribution(
            "A",
            vec![("A".to_string(), 0.9), ("B".to_string(), 0.1)],
            "stub".to_string(),
            1,
            0,
            false,
        )
        .expect("canned"),
    ));
    let probe = Arc::clone(&backend);
    let mut client = LlmClient::new("http://127.0.0.1:9", "stub");
    client.decider.decide_backend = Some(backend);
    let mut s = spec("dup", "A,B");
    s.cacheable = true;
    let cache = DecisionCache::try_new(16).expect("capacity");
    let questions = [
        Question {
            spec: &s,
            state: "st",
            question: "q?",
        },
        Question {
            spec: &s,
            state: "st",
            question: "q?",
        },
    ];
    let out = decide_bulk(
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
    assert_eq!(out.len(), 2);
    assert!(out[0].as_ref().is_ok_and(|d| d.label == "A"));
    assert!(out[1].as_ref().is_ok_and(|d| d.label == "A"));
    assert_eq!(
        probe.requests().len(),
        1,
        "identical misses share one backend call"
    );
}

/// A borrowed pool bound to a different client must fail closed even when
/// the calling client owns a decide backend: the backend owns batching,
/// but a mismatched borrowed pool still refuses before any send.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cached_with_pool_rejects_mismatched_pool_despite_backend() {
    use fluent_llm::decision::{
        BulkAdmission, BulkCache, BulkPool, DecidePool, Decision, DecisionCache, Question,
        ScriptedDecideBackend, decide_bulk,
    };
    use std::sync::Arc;
    let backend = Arc::new(ScriptedDecideBackend::canned(
        Decision::from_distribution(
            "A",
            vec![("A".to_string(), 0.9), ("B".to_string(), 0.1)],
            "stub".to_string(),
            1,
            5,
            false,
        )
        .expect("canned"),
    ));
    let probe = Arc::clone(&backend);
    let client = LlmClient::deciding("http://127.0.0.1:9", "stub", backend);
    // Pool bound to a different model: mismatched even though the client
    // carries its own backend (which would otherwise serve the batch).
    let other = LlmClient::new("http://127.0.0.1:9", "other-model");
    let pool = DecidePool::new(fluent_concurrency::tokio_runtime(), &other, 2, 8);
    let mut s = spec("q", "A,B");
    s.cacheable = true;
    let cache = DecisionCache::try_new(16).expect("capacity");
    let questions = [Question {
        spec: &s,
        state: "st",
        question: "q?",
    }];
    let out = decide_bulk(
        &client,
        &questions,
        BulkPool::Borrowed(&pool),
        BulkAdmission::FailFast,
        Some(BulkCache::new(&cache, None)),
        None,
    )
    .await;
    assert_eq!(out.len(), 1);
    let err = out
        .into_iter()
        .next()
        .unwrap()
        .expect_err("pool mismatch fails closed");
    assert!(
        matches!(err, fluent_llm::decision::DecisionError::Rejected(_)),
        "mismatched pool rejects, got {err:?}"
    );
    assert!(
        probe.requests().is_empty(),
        "no backend send on pool mismatch"
    );
    pool.shutdown().await;
}

/// A non-idempotent redaction hook runs exactly once per cache miss:
/// the miss fans out with the already-scrubbed wire request, never a
/// second scrub of the same text.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cached_miss_applies_non_idempotent_hook_once() {
    use fluent_llm::decision::{
        BulkAdmission, BulkCache, BulkPool, Decision, DecisionCache, DecisionTransport, Question,
        ScriptedDecideBackend, decide_bulk,
    };
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_hook = Arc::clone(&calls);
    // Non-idempotent hook: appends a marker only to the exact raw state.
    // Option labels never contain the marker, so ballot stability holds;
    // a second application would see the already-marked text and skip,
    // but the call count below proves the second scrub never runs.
    let hook: fluent_llm::decision::RedactHook = Arc::new(move |text: &str| {
        if text == "SECRET" {
            calls_hook.fetch_add(1, Ordering::SeqCst);
            format!("{text}[R]")
        } else {
            text.to_string()
        }
    });
    let transport = DecisionTransport::local_only().with_redact(hook);
    let backend = Arc::new(ScriptedDecideBackend::canned(
        Decision::from_distribution(
            "A",
            vec![("A".to_string(), 0.9), ("B".to_string(), 0.1)],
            "stub".to_string(),
            1,
            5,
            false,
        )
        .expect("canned"),
    ));
    let probe = Arc::clone(&backend);
    let client =
        LlmClient::deciding_with_transport("http://127.0.0.1:9", "stub", transport, backend);
    let mut s = spec("q", "A,B");
    s.cacheable = true;
    let cache = DecisionCache::try_new(16).expect("capacity");
    let questions = [Question {
        spec: &s,
        state: "SECRET",
        question: "q?",
    }];
    let out = decide_bulk(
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
    assert_eq!(out.len(), 1);
    assert!(out.into_iter().next().unwrap().is_ok());
    assert_eq!(calls.load(Ordering::SeqCst), 1, "one scrub per miss");
    let requests = probe.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].state, "SECRET[R]",
        "wire carries a single application"
    );
}
