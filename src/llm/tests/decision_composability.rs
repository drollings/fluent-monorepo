//! Consumer-composability verification: the exact shape an external
//! sync caller (e.g. `/opt/src/rust/codanna`) composes from shared
//! primitives — no parallel HTTP client, no hand-rolled ladder, no racy
//! audit side-channel.
//!
//! Migration checklist for the codanna tree (library side is green; the
//! codanna repo applies these):
//!
//! 1. `src/semantic/remote.rs::run_async` (currently
//!    `block_on_shared`) → `common_core::block_on_checked`, so an
//!    ambiguous current-thread context is a typed `BridgeError` instead
//!    of a panic or a wedged bridge.
//! 2. `src/decision/fluent.rs::FluentBackend` (audit `Mutex<Vec<_>>` plus
//!    `audit_skeleton(0, 0)` estimates) → `Decision::request_bytes` /
//!    `response_bytes` populated by `SystemOneBackend`, deleting the
//!    racy audit-scraping mutex and the fabricated sizes.
//! 3. `src/decision/ladder.rs` (manual `check()` + `record_*`, which wedges
//!    half-open on panic) → `DecisionBreaker::acquire_trial` (RAII
//!    `TrialGuard`) or, for batches, `decide_batch_with_ladder` plus the
//!    `SyncJudge::decide_batch_with_ladder` sync twin below.
//! 4. `src/semantic/remote.rs::RemoteEmbedder` (parallel embedder with its
//!    own HTTP client) → `OpenAiEmbedding::builder()` (optional key,
//!    chunked batching, `probe_dimensions_async`), sharing
//!    `common_core::http::shared_http_client`.
//! 5. Score judgments → `SystemOneBackend` with `ScoreWireSchema::ValueLabel`
//!    and a `Score` probe instead of chat-completion JSON to a
//!    non-generative endpoint.

use std::sync::Arc;

use fluent_llm::EmbeddingProvider;

use fluent_llm::decision::{
    BatchRung, DecideRequest, Decision, DecisionBreaker, DecisionCache, DecisionKind,
    DecisionOption, ScoreWireSchema, SyncJudge, SystemOneBackend, SystemOneConfig,
    decide_batch_with_ladder,
};

fn score_request(qid: &str, state: &str) -> DecideRequest {
    DecideRequest {
        instructions: String::new(),
        redacted_policy: None,
        prompt: "Rate.".to_string(),
        state: state.to_string(),
        question: "How relevant?".to_string(),
        question_id: qid.to_string(),
        options: ["1", "2", "3", "4", "5"]
            .iter()
            .map(|label| DecisionOption {
                label: label.to_string(),
                description: String::new(),
            })
            .collect(),
        kind: DecisionKind::Score,
        version: 1,
        timeout: std::time::Duration::from_secs(5),
        model: "m".to_string(),
    }
}

fn score_answer(winner: f64) -> serde_json::Value {
    serde_json::json!({
        "type": "score",
        "score": winner,
        "legend": {
            "1": {"score": 1}, "2": {"score": 2}, "3": {"score": 3},
            "4": {"score": 4}, "5": {"score": 5},
        },
        "probabilities": {"1": 0.05, "2": 0.05, "3": 0.1, "4": 0.1, "5": 0.7},
    })
}

#[test]
fn codanna_shape_end_to_end() {
    // Loopback native endpoint speaking the ValueLabel score dialect.
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(httpmock::Method::POST).path("/v1/systemone");
        then.status(200)
            .header("Content-Type", "application/json")
            .json_body_obj(&serde_json::json!({
                "answers": {
                    "q1": score_answer(5.0),
                    "q2": score_answer(1.0),
                },
            }));
    });
    let transport = fluent_llm::decision::DecisionTransport::local_only();
    let backend = Arc::new(SystemOneBackend::with_config(
        server.base_url(),
        transport,
        SystemOneConfig::builder()
            .score_schema(ScoreWireSchema::ValueLabel)
            .probe_kind(DecisionKind::Score)
            .build(),
    ));
    // Score probe against the mock before judging.
    let support = fluent_llm::client::block_on(backend.probe_native("m"));
    assert_eq!(support, fluent_llm::decision::SystemOneSupport::Supported);

    // Sync caller shape: rule + cache rows resolve without dialing, misses
    // share one backend batch through the sync twin (which honors the
    // client's own backend, pool, and transport).
    let client = fluent_llm::client::LlmClient::deciding("http://127.0.0.1:9", "m", backend);
    let judge = SyncJudge::for_backend(client);
    let cache = DecisionCache::try_new(16).expect("capacity");
    let breaker = DecisionBreaker::new(3, 60_000).expect("breaker");
    let rule = Decision::from_distribution(
        "5",
        vec![("5".to_string(), 0.9), ("1".to_string(), 0.1)],
        "m".to_string(),
        1,
        0,
        false,
    )
    .expect("rule");
    let rules = vec![Some(rule), None, None];
    let requests = vec![
        score_request("", "shared-state"),
        score_request("judged-1", "shared-state"),
        score_request("judged-2", "shared-state"),
    ];
    let keys = vec![
        None,
        Some("judged-1".to_string()),
        Some("judged-2".to_string()),
    ];
    let outcomes = judge
        .decide_batch_with_ladder(&rules, &cache, &breaker, requests, &keys)
        .expect("sync batch bridges");
    assert_eq!(outcomes.len(), 3);
    assert!(matches!(outcomes[0].rung, BatchRung::Rule));
    assert!(matches!(outcomes[1].rung, BatchRung::Judged));
    assert!(matches!(outcomes[2].rung, BatchRung::Judged));
    for outcome in &outcomes[1..] {
        let decision = outcome.decision.as_ref().expect("judged");
        assert!(decision.request_bytes.is_some_and(|n| n > 0));
        assert!(decision.response_bytes.is_some_and(|n| n > 0));
    }
    // One probe POST plus one shared batch POST.
    mock.assert_hits(2);

    // Same async combinator through the checked bridge (the `run_async`
    // replacement): ambiguous contexts refuse instead of panicking.
    let cache2 = DecisionCache::try_new(16).expect("capacity");
    let breaker2 = DecisionBreaker::new(3, 60_000).expect("breaker");
    let backend2 = SystemOneBackend::new(
        server.base_url(),
        fluent_llm::decision::DecisionTransport::local_only(),
    );
    let out: Vec<fluent_llm::decision::BatchRungOutcome> =
        common_core::block_on_checked(decide_batch_with_ladder(
            &[],
            &cache2,
            &breaker2,
            &backend2,
            vec![score_request("q", "st")],
            &[Some("q".to_string())],
        ))
        .expect("checked bridge drives sync callers");
    assert!(matches!(out[0].rung, BatchRung::Judged));
    mock.assert_hits(3);

    // Keyless chunked embeddings share the workspace HTTP client: 5 texts
    // over max_batch_size 2 cost exactly 3 POSTs with no Authorization
    // header and ordered output. Each chunk mock returns exactly as many
    // embeddings as its chunk holds — a short chunk is a wire violation,
    // never silently absorbed.
    let embeddings = httpmock::MockServer::start();
    let authed = embeddings.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/embeddings")
            .header("Authorization", "Bearer anything");
        then.status(200)
            .header("Content-Type", "application/json")
            .body(r#"{"data": [{"embedding": [0.0, 0.0], "index": 0}]}"#);
    });
    let chunk_ab = embeddings.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/embeddings")
            .body_contains(r#"["a","b"]"#);
        then.status(200)
            .header("Content-Type", "application/json")
            .body(
                r#"{"data": [{"embedding": [0.5, 0.5], "index": 0}, {"embedding": [0.6, 0.6], "index": 1}]}"#,
            );
    });
    let chunk_cd = embeddings.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/embeddings")
            .body_contains(r#"["c","d"]"#);
        then.status(200)
            .header("Content-Type", "application/json")
            .body(
                r#"{"data": [{"embedding": [0.7, 0.7], "index": 0}, {"embedding": [0.8, 0.8], "index": 1}]}"#,
            );
    });
    let chunk_only = embeddings.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/embeddings")
            .body_contains(r#"["only"]"#);
        then.status(200)
            .header("Content-Type", "application/json")
            .body(r#"{"data": [{"embedding": [0.9, 0.9], "index": 0}]}"#);
    });
    let provider = fluent_llm::OpenAiEmbedding::builder()
        .model("m".to_string())
        .base_url(embeddings.url(""))
        .dims(2)
        .max_batch_size(2)
        .build()
        .build_provider()
        .expect("keyless chunked build")
        .with_client(common_core::http::test_http_client().clone());
    // Three chunks of (2, 2, 1) texts: unchunked fan-out would cost 1 POST,
    // chunked costs exactly 3, and every chunk carries its own count.
    let batch = provider
        .embed_batch(&["a", "b", "c", "d", "only"])
        .expect("chunked embed");
    assert_eq!(batch.count, 5, "chunks of (2, 2, 1) texts");
    assert_eq!(batch.dims, 2);
    assert_eq!(authed.hits(), 0, "no Authorization header");
    assert_eq!(chunk_ab.hits(), 1, "two-text chunk posts once");
    assert_eq!(chunk_cd.hits(), 1, "two-text chunk posts once");
    assert_eq!(chunk_only.hits(), 1, "one-text chunk posts once");
}
