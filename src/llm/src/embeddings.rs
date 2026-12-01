//! HTTP embedding providers as implementations of the unified
//! `vector-search` provider contract.
//!
//! The provider trait, batch shape, validation, error, in-memory store, and
//! cached decorator live in `vector-search::embed` (single unified stack)
//! and are re-exported below as documented compatibility shims for existing
//! callers — new code imports `vector-search::embed` directly (pinned by the
//! contract-home guard). This module keeps only model-specific HTTP
//! constructors (Ollama, OpenAI-compatible) plus wire-format parsing,
//! implementing the unified trait. Storage backends live in `vector-search`
//! (memory) and `fluent-db` (generic SQLite blob storage adapted in
//! `vector-search`).

#[cfg(feature = "sqlite")]
pub use vector_search::embed::SqliteEmbeddingStore;
pub use vector_search::embed::{
    check_embed_batch_output, validate_embed_batch, BatchEmbedding, CachedEmbeddingProvider,
    EmbeddingError, EmbeddingProvider, EmbeddingStore, MemoryEmbeddingStore, NoopEmbedding,
    DEFAULT_CACHE_LIMIT,
};

use crate::url::validate_https_or_local_http;
use async_trait::async_trait;
use common_core::http::shared_http_client;

pub(crate) fn block_on_provider<F>(future: F) -> F::Output
where
    F: std::future::Future,
{
    crate::client::block_on(future)
}

impl From<crate::url::UrlError> for EmbeddingError {
    fn from(e: crate::url::UrlError) -> Self {
        use crate::url::UrlError;
        match e {
            UrlError::InvalidApiUrl => Self::InvalidApiUrl,
            UrlError::InsecureApiUrl => Self::InsecureApiUrl,
            UrlError::SsrfBlockedUrl => Self::SsrfBlockedUrl,
        }
    }
}

pub struct OllamaEmbedding {
    base_url: String,
    model: String,
    dims: u32,
    /// HTTP client for embedding POSTs. Constructors default to the
    /// workspace shared client (10s connect / 30s total); tests inject
    /// the timeout-free client via [`OllamaEmbedding::with_client`] so
    /// loopback mocks never trip production bounds under load.
    client: reqwest::Client,
}

impl OllamaEmbedding {
    pub fn new(
        model: Option<&str>,
        base_url: Option<&str>,
        dims: u32,
    ) -> Result<Self, EmbeddingError> {
        let base_url = base_url.unwrap_or("http://localhost:11434").to_string();
        validate_https_or_local_http(&base_url)?;
        Ok(Self {
            base_url,
            model: model.unwrap_or("nomic-embed-text").to_string(),
            dims,
            client: shared_http_client().clone(),
        })
    }

    /// Use `client` for embedding POSTs instead of the shared default
    /// (test seam; production constructors keep the bounded client).
    #[must_use]
    pub fn with_client(mut self, client: reqwest::Client) -> Self {
        self.client = client;
        self
    }

    fn ollama_url(&self) -> String {
        format!("{}/api/embed", self.base_url.trim_end_matches('/'))
    }

    #[allow(clippy::needless_pass_by_value)]
    fn ollama_body(input: serde_json::Value, model: &str) -> serde_json::Value {
        serde_json::json!({
            "model": model,
            "input": input,
        })
    }

    pub fn embed_raw(&self, text: &str) -> Result<Vec<f32>, EmbeddingError> {
        if text.is_empty() {
            return Ok(Vec::new());
        }
        let body = Self::ollama_body(serde_json::json!(text), &self.model);
        let resp_bytes = do_http_post(&self.client, &self.ollama_url(), &body, None)?;
        parse_ollama_response(&resp_bytes)
    }
}

#[async_trait]
impl EmbeddingProvider for OllamaEmbedding {
    fn name(&self) -> &'static str {
        "ollama"
    }

    fn dimensions(&self) -> u32 {
        self.dims
    }

    fn embed(&self, text: &str) -> Result<Vec<f32>, EmbeddingError> {
        self.embed_raw(text)
    }

    fn embed_batch(&self, texts: &[&str]) -> Result<BatchEmbedding, EmbeddingError> {
        let inputs: Vec<serde_json::Value> = texts
            .iter()
            .map(|t| serde_json::Value::String(t.to_string()))
            .collect();
        let body = Self::ollama_body(serde_json::Value::Array(inputs), &self.model);
        let resp_bytes = do_http_post(&self.client, &self.ollama_url(), &body, None)?;
        parse_ollama_batch_response(&resp_bytes)
    }

    async fn embed_async(&self, text: &str) -> Result<Vec<f32>, EmbeddingError> {
        if text.is_empty() {
            return Ok(Vec::new());
        }
        let body = Self::ollama_body(serde_json::json!(text), &self.model);
        let resp_bytes = do_http_post_async(&self.client, &self.ollama_url(), &body, None).await?;
        parse_ollama_response(&resp_bytes)
    }

    async fn embed_batch_async(&self, texts: &[&str]) -> Result<BatchEmbedding, EmbeddingError> {
        let inputs: Vec<serde_json::Value> = texts
            .iter()
            .map(|t| serde_json::Value::String(t.to_string()))
            .collect();
        let body = Self::ollama_body(serde_json::Value::Array(inputs), &self.model);
        let resp_bytes = do_http_post_async(&self.client, &self.ollama_url(), &body, None).await?;
        parse_ollama_batch_response(&resp_bytes)
    }
}

pub struct OpenAiEmbedding {
    base_url: String,
    api_key: String,
    model: String,
    dims: u32,
    /// Model-level inference params merged into every embeddings request body
    /// (e.g. `num_ctx` for llama.cpp slot sizing). Kept on the embedding so the
    /// chart HNSW embedder reuses the same slot configuration as the chat
    /// classifier instead of opening a second default-context instance.
    params: Option<serde_json::Value>,
    /// HTTP client for embedding POSTs. Constructors default to the
    /// workspace shared client (10s connect / 30s total); tests inject
    /// the timeout-free client via [`OpenAiEmbedding::with_client`] so
    /// loopback mocks never trip production bounds under load.
    client: reqwest::Client,
}

impl OpenAiEmbedding {
    pub fn new(
        model: Option<&str>,
        base_url: Option<&str>,
        api_key: Option<&str>,
        dims: u32,
    ) -> Result<Self, EmbeddingError> {
        Self::new_with_params(model, base_url, api_key, dims, None)
    }

    pub fn new_with_params(
        model: Option<&str>,
        base_url: Option<&str>,
        api_key: Option<&str>,
        dims: u32,
        params: Option<serde_json::Value>,
    ) -> Result<Self, EmbeddingError> {
        let base_url = base_url.unwrap_or("https://api.openai.com/v1").to_string();
        let api_key = api_key.ok_or(EmbeddingError::NoApiKey)?;
        validate_https_or_local_http(&base_url)?;
        Ok(Self {
            base_url,
            api_key: api_key.to_string(),
            model: model.unwrap_or("text-embedding-3-small").to_string(),
            dims,
            params,
            client: shared_http_client().clone(),
        })
    }

    /// Use `client` for embedding POSTs instead of the shared default
    /// (test seam; production constructors keep the bounded client).
    #[must_use]
    pub fn with_client(mut self, client: reqwest::Client) -> Self {
        self.client = client;
        self
    }

    /// Build the request body merging model-level `params` into the standard
    /// `{"model", "input"}` shape. Core fields cannot be overwritten. The
    /// merge is the shared wire-format helper (`openai::apply_params`) —
    /// same overlay-wins/protected-keys discipline as the chat body.
    fn request_body(&self, input: &serde_json::Value) -> serde_json::Value {
        let mut body = serde_json::json!({
            "model": self.model,
            "input": input,
        });
        crate::openai::apply_params(&mut body, self.params.as_ref(), &["model", "input"]);
        body
    }

    fn embeddings_url(&self) -> String {
        crate::url::embeddings_url(&self.base_url)
    }
}

#[async_trait]
impl EmbeddingProvider for OpenAiEmbedding {
    fn name(&self) -> &'static str {
        "openai"
    }

    fn dimensions(&self) -> u32 {
        self.dims
    }

    fn embed(&self, text: &str) -> Result<Vec<f32>, EmbeddingError> {
        if text.is_empty() {
            return Ok(Vec::new());
        }
        let body = self.request_body(&serde_json::json!(text));
        let resp_bytes = do_http_post(
            &self.client,
            &self.embeddings_url(),
            &body,
            Some(&self.api_key),
        )?;
        parse_openai_response(&resp_bytes)
    }

    fn embed_batch(&self, texts: &[&str]) -> Result<BatchEmbedding, EmbeddingError> {
        let inputs: Vec<serde_json::Value> = texts
            .iter()
            .map(|t| serde_json::Value::String(t.to_string()))
            .collect();
        let body = self.request_body(&serde_json::Value::Array(inputs));
        let resp_bytes = do_http_post(
            &self.client,
            &self.embeddings_url(),
            &body,
            Some(&self.api_key),
        )?;
        parse_openai_batch_response(&resp_bytes)
    }

    async fn embed_async(&self, text: &str) -> Result<Vec<f32>, EmbeddingError> {
        if text.is_empty() {
            return Ok(Vec::new());
        }
        let body = self.request_body(&serde_json::json!(text));
        let resp_bytes = do_http_post_async(
            &self.client,
            &self.embeddings_url(),
            &body,
            Some(&self.api_key),
        )
        .await?;
        parse_openai_response(&resp_bytes)
    }

    async fn embed_batch_async(&self, texts: &[&str]) -> Result<BatchEmbedding, EmbeddingError> {
        let inputs: Vec<serde_json::Value> = texts
            .iter()
            .map(|t| serde_json::Value::String(t.to_string()))
            .collect();
        let body = self.request_body(&serde_json::Value::Array(inputs));
        let resp_bytes = do_http_post_async(
            &self.client,
            &self.embeddings_url(),
            &body,
            Some(&self.api_key),
        )
        .await?;
        parse_openai_batch_response(&resp_bytes)
    }
}

/// Embedding POST over a caller-supplied HTTP client. Production callers
/// pass the workspace shared client (connection pooling, 10s connect /
/// 30s total timeouts); tests pass the timeout-free client so loopback
/// mocks never trip production bounds under load.
async fn do_http_post_async(
    client: &reqwest::Client,
    url: &str,
    body: &serde_json::Value,
    auth_header: Option<&str>,
) -> Result<Vec<u8>, EmbeddingError> {
    let mut req = client.post(url);
    req = req.header("Content-Type", "application/json");
    if let Some(token) = auth_header {
        req = req.header("Authorization", &format!("Bearer {token}"));
    }
    let resp = req
        .json(&body)
        .send()
        .await
        .map_err(|e| EmbeddingError::RequestFailed(e.to_string()))?;
    let status = resp.status();
    if status.as_u16() >= 400 {
        let text = resp.text().await.unwrap_or_default();
        return Err(EmbeddingError::RequestFailed(format!(
            "HTTP {status}: {text}",
        )));
    }
    resp.bytes()
        .await
        .map(|b| b.to_vec())
        .map_err(|e| EmbeddingError::RequestFailed(e.to_string()))
}

/// Sync HTTP POST adapter over the async core above.
fn do_http_post(
    client: &reqwest::Client,
    url: &str,
    body: &serde_json::Value,
    auth_header: Option<&str>,
) -> Result<Vec<u8>, EmbeddingError> {
    crate::client::block_on(do_http_post_async(client, url, body, auth_header))
}

fn parse_float_array(arr: &[serde_json::Value]) -> Result<Vec<f32>, EmbeddingError> {
    arr.iter()
        .map(|x| {
            x.as_f64()
                .map(|v| v as f32)
                .ok_or_else(|| EmbeddingError::ParseError("non-float in embedding".into()))
        })
        .collect()
}

fn parse_batch_embeddings(arrays: &[Vec<f32>]) -> BatchEmbedding {
    let count = arrays.len();
    let dims = arrays.first().map_or(0, Vec::len);
    let flat = arrays.iter().flatten().copied().collect();
    BatchEmbedding { flat, count, dims }
}

pub fn parse_ollama_response(json: &[u8]) -> Result<Vec<f32>, EmbeddingError> {
    let v: serde_json::Value =
        serde_json::from_slice(json).map_err(|e| EmbeddingError::ParseError(e.to_string()))?;
    let embeddings = v["embeddings"]
        .as_array()
        .ok_or_else(|| EmbeddingError::ParseError("missing embeddings array".into()))?;
    let first = embeddings
        .first()
        .ok_or_else(|| EmbeddingError::ParseError("empty embeddings array".into()))?;
    let arr = first
        .as_array()
        .ok_or_else(|| EmbeddingError::ParseError("embedding is not an array".into()))?;
    parse_float_array(arr)
}

pub fn parse_ollama_batch_response(json: &[u8]) -> Result<BatchEmbedding, EmbeddingError> {
    let v: serde_json::Value =
        serde_json::from_slice(json).map_err(|e| EmbeddingError::ParseError(e.to_string()))?;
    let embeddings = v["embeddings"]
        .as_array()
        .ok_or_else(|| EmbeddingError::ParseError("missing embeddings array".into()))?;
    let arrays: Result<Vec<Vec<f32>>, EmbeddingError> = embeddings
        .iter()
        .map(|emb| {
            let arr = emb
                .as_array()
                .ok_or_else(|| EmbeddingError::ParseError("embedding is not an array".into()))?;
            parse_float_array(arr)
        })
        .collect();
    Ok(parse_batch_embeddings(&arrays?))
}

pub fn parse_openai_response(json: &[u8]) -> Result<Vec<f32>, EmbeddingError> {
    let v: serde_json::Value =
        serde_json::from_slice(json).map_err(|e| EmbeddingError::ParseError(e.to_string()))?;
    let data = v["data"]
        .as_array()
        .ok_or_else(|| EmbeddingError::ParseError("missing data array".into()))?;
    let first = data
        .first()
        .ok_or_else(|| EmbeddingError::ParseError("empty data array".into()))?;
    let embedding = first["embedding"]
        .as_array()
        .ok_or_else(|| EmbeddingError::ParseError("missing embedding field".into()))?;
    parse_float_array(embedding)
}

pub fn parse_openai_batch_response(json: &[u8]) -> Result<BatchEmbedding, EmbeddingError> {
    let v: serde_json::Value =
        serde_json::from_slice(json).map_err(|e| EmbeddingError::ParseError(e.to_string()))?;
    let data = v["data"]
        .as_array()
        .ok_or_else(|| EmbeddingError::ParseError("missing data array".into()))?;
    let arrays: Result<Vec<Vec<f32>>, EmbeddingError> = data
        .iter()
        .map(|entry| {
            let embedding = entry["embedding"]
                .as_array()
                .ok_or_else(|| EmbeddingError::ParseError("missing embedding field".into()))?;
            parse_float_array(embedding)
        })
        .collect();
    Ok(parse_batch_embeddings(&arrays?))
}

pub fn create_embedding_provider(
    name: &str,
    model: Option<&str>,
    base_url: Option<&str>,
    api_key: Option<&str>,
    dims: u32,
    cache_limit: Option<usize>,
    params: Option<&serde_json::Value>,
) -> Result<Box<dyn EmbeddingProvider>, EmbeddingError> {
    let limit = cache_limit.unwrap_or(DEFAULT_CACHE_LIMIT);
    let provider: Box<dyn EmbeddingProvider> = match name {
        "none" => Box::new(NoopEmbedding::new(dims)),
        "ollama" => Box::new(CachedEmbeddingProvider::new_with_limit(
            OllamaEmbedding::new(model, base_url, dims)?,
            limit,
        )),
        "openai" => Box::new(CachedEmbeddingProvider::new_with_limit(
            OpenAiEmbedding::new_with_params(model, base_url, api_key, dims, params.cloned())?,
            limit,
        )),
        _ => {
            if let Some(ollama_model) = name.strip_prefix("ollama:") {
                Box::new(CachedEmbeddingProvider::new_with_limit(
                    OllamaEmbedding::new(Some(ollama_model), base_url, dims)?,
                    limit,
                ))
            } else if let Some(llama_model) = name.strip_prefix("llama:") {
                Box::new(CachedEmbeddingProvider::new_with_limit(
                    OpenAiEmbedding::new_with_params(
                        Some(llama_model),
                        base_url,
                        api_key.or(Some("local")),
                        dims,
                        params.cloned(),
                    )?,
                    limit,
                ))
            } else if let Some(custom_url) = name.strip_prefix("custom:") {
                Box::new(CachedEmbeddingProvider::new_with_limit(
                    OpenAiEmbedding::new_with_params(
                        model,
                        Some(custom_url),
                        api_key,
                        dims,
                        params.cloned(),
                    )?,
                    limit,
                ))
            } else {
                return Err(EmbeddingError::UnknownProvider(name.to_string()));
            }
        }
    };
    Ok(provider)
}

#[cfg(test)]
#[path = "../tests/embeddings.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/embed_cache.rs"]
mod embed_cache_tests;
