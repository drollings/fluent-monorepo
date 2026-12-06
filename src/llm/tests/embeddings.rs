use super::*;
use common_core::hash::content_hash_with_model;
use common_core::http::test_http_client;

/// Timeout-free HTTP client for loopback-mock tests: the providers default
/// to the bounded shared client (correct for production), but its 30s
/// total bound trips under full-workspace parallel load even on loopback,
/// so every mock test below injects this client instead.
fn mock_client() -> reqwest::Client {
    test_http_client().clone()
}
#[test]
fn create_noop_provider() {
    let p = create_embedding_provider("none", None, None, None, 768, None, None).unwrap();
    assert_eq!(p.name(), "none");
    assert_eq!(p.dimensions(), 768);
}

#[test]
fn create_unknown_provider() {
    let result = create_embedding_provider("bogus", None, None, None, 0, None, None);
    assert!(result.is_err());
}

#[test]
fn noop_embedding_returns_empty() {
    let p = NoopEmbedding::new(768);
    let vec = p.embed("hello").unwrap();
    assert!(vec.is_empty(), "expected empty");
}

#[test]
fn noop_embed_batch() {
    let p = NoopEmbedding::new(768);
    let batch = p.embed_batch(&[]).unwrap();
    assert_eq!(batch.count, 0);
    assert_eq!(batch.dims, 0);
    assert!(batch.flat.is_empty(), "expected empty");

    let batch = p.embed_batch(&["a"]).unwrap();
    assert_eq!(batch.count, 1);
    assert_eq!(batch.dims, 0);

    let batch = p.embed_batch(&["a", "b", "c"]).unwrap();
    assert_eq!(batch.count, 3);
}

#[test]
fn batch_embedding_vector_access() {
    let batch = BatchEmbedding {
        flat: vec![0.1, 0.2, 0.3, 0.4, 0.5, 0.6],
        count: 2,
        dims: 3,
    };
    assert_eq!(batch.vector(0), &[0.1, 0.2, 0.3]);
    assert_eq!(batch.vector(1), &[0.4, 0.5, 0.6]);
}

#[test]
fn batch_embedding_try_vector_bounds() {
    let batch = BatchEmbedding {
        flat: vec![0.1, 0.2, 0.3, 0.4, 0.5, 0.6],
        count: 2,
        dims: 3,
    };
    assert_eq!(batch.try_vector(0), Some(&[0.1, 0.2, 0.3][..]));
    assert_eq!(batch.try_vector(1), Some(&[0.4, 0.5, 0.6][..]));
    assert_eq!(batch.try_vector(2), None);
    assert_eq!(batch.try_vector(100), None);
}

#[test]
fn ollama_embedding_init() {
    let p = OllamaEmbedding::new(Some("llama3"), Some("http://localhost:11434"), 4096).unwrap();
    assert_eq!(p.name(), "ollama");
}

#[test]
fn parse_ollama_response_valid() {
    let json = br#"{"embeddings": [[0.1, 0.2, 0.3]]}"#;
    let vec = parse_ollama_response(json).unwrap();
    assert_eq!(vec.len(), 3);
    assert!((vec[0] - 0.1).abs() < 1e-6);
}

#[test]
fn parse_ollama_response_truncated_json() {
    let json = br#"{"embeddings": ["#;
    let result = parse_ollama_response(json);
    assert!(result.is_err());
}

#[test]
fn parse_ollama_response_wrong_structure() {
    let json = br#"{"foo": "bar"}"#;
    let result = parse_ollama_response(json);
    assert!(result.is_err());
}

#[test]
fn parse_ollama_batch_response_valid() {
    let json = br#"{"embeddings": [[0.1, 0.2], [0.3, 0.4]]}"#;
    let batch = parse_ollama_batch_response(json).unwrap();
    assert_eq!(batch.count, 2);
    assert_eq!(batch.dims, 2);
    assert_eq!(batch.flat.len(), 4);
    assert!((batch.vector(0)[0] - 0.1).abs() < 1e-6);
    assert!((batch.vector(1)[1] - 0.4).abs() < 1e-6);
}

#[test]
fn parse_openai_response_valid() {
    let json = br#"{"data": [{"embedding": [0.1, 0.2, 0.3], "index": 0}]}"#;
    let vec = parse_openai_response(json).unwrap();
    assert_eq!(vec.len(), 3);
}

#[test]
fn parse_openai_response_truncated_json() {
    let json = br#"{"data": ["#;
    let result = parse_openai_response(json);
    assert!(result.is_err());
}

#[test]
fn parse_openai_batch_response_valid() {
    let json = br#"{"data": [{"embedding": [0.1, 0.2], "index": 0}, {"embedding": [0.3, 0.4], "index": 1}]}"#;
    let batch = parse_openai_batch_response(json).unwrap();
    assert_eq!(batch.count, 2);
    assert_eq!(batch.dims, 2);
    assert_eq!(batch.flat.len(), 4);
}

#[test]
fn factory_ollama_prefix() {
    let p = create_embedding_provider(
        "ollama:llama3",
        None,
        Some("http://localhost:11434"),
        None,
        4096,
        None,
        None,
    )
    .unwrap();
    assert_eq!(p.name(), "ollama");
}

#[test]
fn factory_custom_prefix() {
    let p = create_embedding_provider(
        "custom:https://upstream.test:8080",
        None,
        None,
        Some("sk-test"),
        768,
        None,
        None,
    )
    .unwrap();
    assert_eq!(p.name(), "openai");
}

#[test]
fn content_hash_deterministic_and_model_sensitive() {
    let h1 = content_hash_with_model("text", "model-a");
    let h2 = content_hash_with_model("text", "model-a");
    assert_eq!(h1, h2);
    let h3 = content_hash_with_model("text", "model-b");
    assert_ne!(h1, h3);
}

#[test]
fn empty_text_returns_empty_skip_http() {
    let p = OllamaEmbedding::new(None, Some("http://localhost:11434"), 768).unwrap();
    let vec = p.embed("").unwrap();
    assert!(vec.is_empty(), "expected empty");
}

#[test]
fn ollama_embed_with_mock_http() {
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(httpmock::Method::POST).path("/api/embed");
        then.status(200)
            .header("Content-Type", "application/json")
            .body(r#"{"embeddings": [[0.1, 0.2, 0.3]]}"#);
    });
    let p = OllamaEmbedding::new(Some("test"), Some(&server.url("")), 3)
        .unwrap()
        .with_client(mock_client());
    let vec = p.embed("hello").unwrap();
    assert_eq!(vec.len(), 3);
    assert!((vec[0] - 0.1).abs() < 1e-6);
    mock.assert();
}

#[test]
fn ollama_embed_http_error() {
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(httpmock::Method::POST).path("/api/embed");
        then.status(500).body("Internal Server Error");
    });
    let p = OllamaEmbedding::new(Some("test"), Some(&server.url("")), 3)
        .unwrap()
        .with_client(mock_client());
    let result = p.embed("hello");
    assert!(result.is_err());
    mock.assert();
}

#[test]
fn ollama_embed_batch_with_mock_http() {
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(httpmock::Method::POST).path("/api/embed");
        then.status(200)
            .header("Content-Type", "application/json")
            .body(r#"{"embeddings": [[0.1, 0.2], [0.3, 0.4]]}"#);
    });
    let p = OllamaEmbedding::new(Some("test"), Some(&server.url("")), 2)
        .unwrap()
        .with_client(mock_client());
    let batch = p.embed_batch(&["a", "b"]).unwrap();
    assert_eq!(batch.count, 2);
    assert_eq!(batch.dims, 2);
    mock.assert();
}

#[test]
fn do_http_post_outside_runtime_uses_fallback() {
    // Plain #[test] thread has no active tokio runtime; do_http_post must
    // fall back to the process-wide runtime instead of panicking.
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(httpmock::Method::POST).path("/api/embed");
        then.status(200)
            .header("Content-Type", "application/json")
            .body(r#"{"embeddings": [[0.1, 0.2]]}"#);
    });
    let body = serde_json::json!({"model": "test", "input": ["x"]});
    let bytes = do_http_post(&mock_client(), &server.url("/api/embed"), &body, None).unwrap();
    assert!(serde_json::from_slice::<serde_json::Value>(&bytes).is_ok());
    mock.assert();
}

#[tokio::test(flavor = "multi_thread")]
async fn do_http_post_inside_runtime_uses_block_in_place() {
    // Inside a tokio runtime, do_http_post must use block_in_place, not
    // construct a second runtime (which would panic).
    let server = httpmock::MockServer::start_async().await;
    let mock = server
        .mock_async(|when, then| {
            when.method(httpmock::Method::POST).path("/api/embed");
            then.status(200)
                .header("Content-Type", "application/json")
                .body(r#"{"embeddings": [[0.1, 0.2]]}"#);
        })
        .await;
    let body = serde_json::json!({"model": "test", "input": ["x"]});
    let bytes = do_http_post(&mock_client(), &server.url("/api/embed"), &body, None).unwrap();
    assert!(serde_json::from_slice::<serde_json::Value>(&bytes).is_ok());
    mock.assert_async().await;
}

#[test]
fn openai_embed_with_mock_http() {
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/embeddings")
            .header("Authorization", "Bearer sk-test");
        then.status(200)
            .header("Content-Type", "application/json")
            .body(r#"{"data": [{"embedding": [0.1, 0.2, 0.3], "index": 0}]}"#);
    });
    let p = OpenAiEmbedding::new(
        Some("text-embedding-3-small"),
        Some(&server.url("")),
        Some("sk-test"),
        3,
    )
    .unwrap()
    .with_client(mock_client());
    let vec = p.embed("hello").unwrap();
    assert_eq!(vec.len(), 3);
    mock.assert();
}

#[test]
fn openai_embed_http_error() {
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(httpmock::Method::POST).path("/v1/embeddings");
        then.status(401).body("Unauthorized");
    });
    let p = OpenAiEmbedding::new(None, Some(&server.url("")), Some("sk-bad"), 3)
        .unwrap()
        .with_client(mock_client());
    let result = p.embed("hello");
    assert!(result.is_err());
    mock.assert();
}

#[test]
fn openai_embed_batch_with_mock_http() {
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/embeddings");
        then.status(200)
            .header("Content-Type", "application/json")
            .body(r#"{"data": [{"embedding": [0.1, 0.2], "index": 0}, {"embedding": [0.3, 0.4], "index": 1}]}"#);
    });
    let p = OpenAiEmbedding::new(None, Some(&server.url("")), Some("sk-test"), 2)
        .unwrap()
        .with_client(mock_client());
    let batch = p.embed_batch(&["a", "b"]).unwrap();
    assert_eq!(batch.count, 2);
    assert_eq!(batch.dims, 2);
    mock.assert();
}

#[test]
fn parse_ollama_batch_empty() {
    let json = br#"{"embeddings": []}"#;
    let batch = parse_ollama_batch_response(json).unwrap();
    assert_eq!(batch.count, 0);
    assert_eq!(batch.dims, 0);
    assert!(batch.flat.is_empty(), "expected empty");
}

#[test]
fn parse_openai_batch_empty() {
    let json = br#"{"data": []}"#;
    let batch = parse_openai_batch_response(json).unwrap();
    assert_eq!(batch.count, 0);
    assert_eq!(batch.dims, 0);
    assert!(batch.flat.is_empty(), "expected empty");
}

#[tokio::test]
async fn test_ollama_embed_async_with_mock() {
    let server = httpmock::MockServer::start_async().await;
    let mock = server
        .mock_async(|when, then| {
            when.method(httpmock::Method::POST).path("/api/embed");
            then.status(200)
                .header("Content-Type", "application/json")
                .body(r#"{"embeddings": [[0.1, 0.2, 0.3]]}"#);
        })
        .await;
    let p = OllamaEmbedding::new(Some("test"), Some(&server.url("")), 3)
        .unwrap()
        .with_client(mock_client());
    let vec = p.embed_async("hello").await.unwrap();
    assert_eq!(vec.len(), 3);
    mock.assert_async().await;
}

#[tokio::test]
async fn test_openai_embed_async_with_mock() {
    let server = httpmock::MockServer::start_async().await;
    let mock = server
        .mock_async(|when, then| {
            when.method(httpmock::Method::POST)
                .path("/v1/embeddings")
                .header("Authorization", "Bearer sk-test");
            then.status(200)
                .header("Content-Type", "application/json")
                .body(r#"{"data": [{"embedding": [0.1, 0.2, 0.3], "index": 0}]}"#);
        })
        .await;
    let p = OpenAiEmbedding::new(
        Some("text-embedding-3-small"),
        Some(&server.url("")),
        Some("sk-test"),
        3,
    )
    .unwrap()
    .with_client(mock_client());
    let vec = p.embed_async("hello").await.unwrap();
    assert_eq!(vec.len(), 3);
    mock.assert_async().await;
}

#[test]
fn noop_embedding_dimensions() {
    let p = NoopEmbedding::new(512);
    assert_eq!(p.dimensions(), 512);
}

#[test]
fn ollama_embedding_dimensions() {
    let p = OllamaEmbedding::new(None, Some("http://localhost:11434"), 768).unwrap();
    assert_eq!(p.dimensions(), 768);
}

#[test]
fn ollama_default_constructor() {
    let p = OllamaEmbedding::new(None, None, 768).unwrap();
    assert_eq!(p.name(), "ollama");
}

#[tokio::test]
async fn ollama_embed_async_empty_text() {
    let p = OllamaEmbedding::new(None, Some("http://localhost:11434"), 3).unwrap();
    let vec = p.embed_async("").await.unwrap();
    assert!(vec.is_empty(), "expected empty");
}

#[tokio::test]
async fn noop_embed_async_delegates() {
    let p = NoopEmbedding::new(768);
    let vec = p.embed_async("hello").await.unwrap();
    assert!(vec.is_empty(), "expected empty");
}

#[tokio::test]
async fn noop_embed_batch_async_delegates() {
    let p = NoopEmbedding::new(768);
    let batch = p.embed_batch_async(&["a", "b"]).await.unwrap();
    assert_eq!(batch.count, 2);
}

#[tokio::test]
async fn ollama_embed_batch_async_with_mock() {
    let server = httpmock::MockServer::start_async().await;
    let mock = server
        .mock_async(|when, then| {
            when.method(httpmock::Method::POST).path("/api/embed");
            then.status(200)
                .header("Content-Type", "application/json")
                .body(r#"{"embeddings": [[0.1, 0.2], [0.3, 0.4]]}"#);
        })
        .await;
    let p = OllamaEmbedding::new(Some("test"), Some(&server.url("")), 2)
        .unwrap()
        .with_client(mock_client());
    let batch = p.embed_batch_async(&["a", "b"]).await.unwrap();
    assert_eq!(batch.count, 2);
    assert_eq!(batch.dims, 2);
    mock.assert_async().await;
}

#[tokio::test]
async fn openai_embed_batch_async_with_mock() {
    let server = httpmock::MockServer::start_async().await;
    let mock = server.mock_async(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/embeddings");
        then.status(200)
            .header("Content-Type", "application/json")
            .body(r#"{"data": [{"embedding": [0.1, 0.2], "index": 0}, {"embedding": [0.3, 0.4], "index": 1}]}"#);
    }).await;
    let p = OpenAiEmbedding::new(
        Some("text-embedding-3-small"),
        Some(&server.url("")),
        Some("sk-test"),
        2,
    )
    .unwrap()
    .with_client(mock_client());
    let batch = p.embed_batch_async(&["a", "b"]).await.unwrap();
    assert_eq!(batch.count, 2);
    assert_eq!(batch.dims, 2);
    mock.assert_async().await;
}

#[test]
fn create_provider_ollama_prefix_custom_url() {
    let result = create_embedding_provider(
        "ollama:llama3",
        None,
        Some("http://localhost:11434"),
        None,
        4096,
        None,
        None,
    );
    assert!(result.is_ok());
}

#[test]
fn openai_embed_forwards_slot_params_in_request_body() {
    // The chart HNSW embedder must send the same `num_ctx` slot sizing as
    // the chat classifier — otherwise the gguf server opens a second
    // default-context instance for the same model (pipeline.rs test
    // documents the same failure mode for chat).
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/embeddings")
            .body_contains("num_ctx")
            .body_contains("\"num_ctx\":98304");
        then.status(200)
            .header("Content-Type", "application/json")
            .body(r#"{"data": [{"embedding": [0.1, 0.2, 0.3], "index": 0}]}"#);
    });
    let p = OpenAiEmbedding::new_with_params(
        Some("text-embedding-3-small"),
        Some(&server.url("")),
        Some("sk-test"),
        3,
        Some(serde_json::json!({"num_ctx": 98304, "parallel": 3})),
    )
    .unwrap()
    .with_client(mock_client());
    let vec = p.embed("hello").unwrap();
    assert_eq!(vec.len(), 3);
    mock.assert();
}

#[test]
fn openai_embed_params_cannot_override_model_or_input() {
    // Core fields are authoritative: `params` may supply slot sizing but
    // must never clobber `model`/`input`.
    let server = httpmock::MockServer::start();
    let mock = server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/embeddings")
            .body_contains("\"model\":\"text-embedding-3-small\"")
            .body_contains("\"input\":\"hello\"");
        then.status(200)
            .header("Content-Type", "application/json")
            .body(r#"{"data": [{"embedding": [0.1, 0.2, 0.3], "index": 0}]}"#);
    });
    let p = OpenAiEmbedding::new_with_params(
        Some("text-embedding-3-small"),
        Some(&server.url("")),
        Some("sk-test"),
        3,
        Some(serde_json::json!({"model": "evil", "input": "evil", "num_ctx": 98304})),
    )
    .unwrap()
    .with_client(mock_client());
    let vec = p.embed("hello").unwrap();
    assert_eq!(vec.len(), 3);
    mock.assert();
}

#[test]
fn batch_size_validation_rejects_oversize_batches() {
    validate_embed_batch(0, 8).unwrap();
    validate_embed_batch(8, 8).unwrap();
    let error = validate_embed_batch(9, 8).unwrap_err();
    assert!(error.to_string().contains("batch size"), "{error}");
    assert!(matches!(
        error,
        EmbeddingError::BatchTooLarge { size: 9, max: 8 }
    ));
}

#[test]
fn batch_output_validation_checks_shape_values_and_truncation() {
    let good = BatchEmbedding {
        flat: vec![1.0, 0.0, 0.0, 1.0],
        count: 2,
        dims: 2,
    };
    check_embed_batch_output(&good, 2, 2, &[]).unwrap();
    check_embed_batch_output(&good, 2, 2, &[1]).unwrap();

    let error = check_embed_batch_output(&good, 1, 2, &[]).unwrap_err();
    assert!(error.to_string().contains("wrong number"), "{error}");
    let error = check_embed_batch_output(&good, 2, 3, &[]).unwrap_err();
    assert!(error.to_string().contains("wrong dimension"), "{error}");
    let ragged = BatchEmbedding {
        flat: vec![1.0, 0.0, 0.0],
        count: 2,
        dims: 2,
    };
    let error = check_embed_batch_output(&ragged, 2, 2, &[]).unwrap_err();
    assert!(error.to_string().contains("flat length"), "{error}");
    let non_finite = BatchEmbedding {
        flat: vec![1.0, f32::NAN, 0.0, 1.0],
        count: 2,
        dims: 2,
    };
    let error = check_embed_batch_output(&non_finite, 2, 2, &[]).unwrap_err();
    assert!(error.to_string().contains("non-finite"), "{error}");
    for bad_truncation in [vec![2], vec![1, 1]] {
        let error = check_embed_batch_output(&good, 2, 2, &bad_truncation).unwrap_err();
        assert!(error.to_string().contains("truncated"), "{error}");
    }
}

#[test]
fn create_provider_llama_prefix_builds_offline() {
    // The repo config declares `models.embed = "llama:embed"` (OpenAI-
    // compatible embeddings at the provider base URL). Construction must
    // be pure offline (no dial) — the network only happens at embed time.
    let result = create_embedding_provider(
        "llama:embed",
        None,
        Some("http://localhost:8080"),
        None,
        768,
        None,
        None,
    );
    let provider = result.expect("llama: scheme must build");
    assert_eq!(provider.dimensions(), 768);
}

#[test]
fn embed_error_display() {
    let err = EmbeddingError::NoApiKey;
    assert_eq!(format!("{err}"), "no API key provided");
}

#[test]
fn embed_error_unknown_provider() {
    assert_eq!(
        format!("{}", EmbeddingError::UnknownProvider("ollama".into())),
        "unknown provider: ollama"
    );
}

#[test]
fn embed_error_request_failed() {
    assert_eq!(
        format!("{}", EmbeddingError::RequestFailed("timeout".into())),
        "embedding request failed: timeout"
    );
}

#[test]
fn embed_error_unit_variants() {
    assert_eq!(
        format!("{}", EmbeddingError::InvalidApiUrl),
        "invalid API URL"
    );
    assert_eq!(
        format!("{}", EmbeddingError::InsecureApiUrl),
        "insecure API URL"
    );
    assert_eq!(
        format!("{}", EmbeddingError::SsrfBlockedUrl),
        "SSRF blocked URL"
    );
}

#[test]
fn embed_error_parse() {
    assert_eq!(
        format!("{}", EmbeddingError::ParseError("bad json".into())),
        "parse error: bad json"
    );
}

#[test]
fn openai_builder_without_key_omits_authorization() {
    // An unauthenticated endpoint must never see an Authorization header:
    // the auth-matching mock stays at zero hits while the open mock
    // serves the request.
    let server = httpmock::MockServer::start();
    let authed = server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/embeddings")
            .header("Authorization", "Bearer anything");
        then.status(200)
            .header("Content-Type", "application/json")
            .body(r#"{"data": [{"embedding": [0.1, 0.2, 0.3], "index": 0}]}"#);
    });
    let open = server.mock(|when, then| {
        when.method(httpmock::Method::POST).path("/v1/embeddings");
        then.status(200)
            .header("Content-Type", "application/json")
            .body(r#"{"data": [{"embedding": [0.1, 0.2, 0.3], "index": 0}]}"#);
    });
    let p = OpenAiEmbedding::builder()
        .model("m".to_string())
        .base_url(server.url(""))
        .dims(3)
        .build()
        .build_provider()
        .expect("keyless build")
        .with_client(mock_client());
    let vec = p.embed("hello").expect("keyless embed");
    assert_eq!(vec.len(), 3);
    assert_eq!(authed.hits(), 0, "no Authorization header sent");
    assert_eq!(open.hits(), 1);
}

#[test]
fn openai_builder_chunks_batches_in_order() {
    let server = httpmock::MockServer::start();
    // Chunk identity rides the input words: each mock only matches its
    // own slice, so a misordered assembly cannot hide.
    let m0 = server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/embeddings")
            .body_contains("t0")
            .body_contains("t1");
        then.status(200)
            .header("Content-Type", "application/json")
            .body(r#"{"data": [{"embedding": [0.0, 0.0], "index": 0}, {"embedding": [1.0, 1.0], "index": 1}]}"#);
    });
    let m1 = server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/embeddings")
            .body_contains("t2")
            .body_contains("t3");
        then.status(200)
            .header("Content-Type", "application/json")
            .body(r#"{"data": [{"embedding": [2.0, 2.0], "index": 0}, {"embedding": [3.0, 3.0], "index": 1}]}"#);
    });
    let m2 = server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/embeddings")
            .body_contains("t4");
        then.status(200)
            .header("Content-Type", "application/json")
            .body(r#"{"data": [{"embedding": [4.0, 4.0], "index": 0}]}"#);
    });
    let p = OpenAiEmbedding::builder()
        .model("m".to_string())
        .base_url(server.url(""))
        .api_key("sk-test".to_string())
        .dims(2)
        .max_batch_size(2)
        .build()
        .build_provider()
        .expect("chunked build")
        .with_client(mock_client());
    let batch = p
        .embed_batch(&["t0", "t1", "t2", "t3", "t4"])
        .expect("chunked batch");
    assert_eq!(batch.count, 5);
    assert_eq!(batch.dims, 2);
    for i in 0..5 {
        assert_eq!(
            batch.vector(i),
            &[i as f32, i as f32],
            "chunk assembly preserves input order"
        );
    }
    assert_eq!(m0.hits() + m1.hits() + m2.hits(), 3, "three chunked POSTs");
}

#[tokio::test]
async fn openai_probe_reports_width_and_mismatch() {
    let server = httpmock::MockServer::start_async().await;
    server
        .mock_async(|when, then| {
            when.method(httpmock::Method::POST).path("/v1/embeddings");
            then.status(200)
                .header("Content-Type", "application/json")
                .body(r#"{"data": [{"embedding": [0.1, 0.2, 0.3], "index": 0}]}"#);
        })
        .await;
    let dims = OpenAiEmbedding::probe_dimensions_async(&server.url(""), "m", None, &mock_client())
        .await
        .expect("probe measures width");
    assert_eq!(dims, 3);
    // Inconsistent entry widths are a dimension mismatch, never a silent
    // first-row width.
    let bad = httpmock::MockServer::start_async().await;
    bad.mock_async(|when, then| {
        when.method(httpmock::Method::POST).path("/v1/embeddings");
        then.status(200)
            .header("Content-Type", "application/json")
            .body(r#"{"data": [{"embedding": [0.1, 0.2, 0.3], "index": 0}, {"embedding": [0.1], "index": 1}]}"#);
    })
    .await;
    let err = OpenAiEmbedding::probe_dimensions_async(&bad.url(""), "m", None, &mock_client())
        .await
        .expect_err("ragged widths mismatch");
    assert!(
        matches!(err, EmbeddingError::InvalidBatchOutput(_)),
        "got {err:?}"
    );
}

#[test]
fn chunked_batch_rejects_short_chunk_output() {
    // A chunk that returns 2 embeddings for 1 text is a wire violation:
    // the batch fails with `InvalidBatchOutput` instead of misaligning or
    // silently absorbing the extra vector.
    let server = httpmock::MockServer::start();
    let _mock = server.mock(|when, then| {
        when.method(httpmock::Method::POST).path("/v1/embeddings");
        then.status(200)
            .header("Content-Type", "application/json")
            .body(r#"{"data": [{"embedding": [0.0, 0.0], "index": 0}, {"embedding": [1.0, 1.0], "index": 1}]}"#);
    });
    let p = OpenAiEmbedding::builder()
        .model("m".to_string())
        .base_url(server.url(""))
        .api_key("sk-test".to_string())
        .dims(2)
        .max_batch_size(8)
        .build()
        .build_provider()
        .expect("chunked build")
        .with_client(mock_client());
    let error = p
        .embed_batch(&["only"])
        .expect_err("short chunk must fail loudly");
    assert!(
        matches!(error, EmbeddingError::InvalidBatchOutput(_)),
        "short chunk is InvalidBatchOutput, got {error:?}"
    );
}

#[tokio::test]
async fn chunked_batch_async_rejects_short_chunk_output() {
    let server = httpmock::MockServer::start_async().await;
    server
        .mock_async(|when, then| {
            when.method(httpmock::Method::POST).path("/v1/embeddings");
            then.status(200)
                .header("Content-Type", "application/json")
                .body(r#"{"data": [{"embedding": [0.0, 0.0], "index": 0}, {"embedding": [1.0, 1.0], "index": 1}]}"#);
        })
        .await;
    let p = OpenAiEmbedding::builder()
        .model("m".to_string())
        .base_url(server.url(""))
        .api_key("sk-test".to_string())
        .dims(2)
        .max_batch_size(8)
        .build()
        .build_provider()
        .expect("chunked build")
        .with_client(mock_client());
    let error = p
        .embed_batch_async(&["only"])
        .await
        .expect_err("short chunk must fail loudly");
    assert!(
        matches!(error, EmbeddingError::InvalidBatchOutput(_)),
        "short chunk is InvalidBatchOutput, got {error:?}"
    );
}
