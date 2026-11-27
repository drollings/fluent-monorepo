//! Remote embedding backends behind [`EmbeddingProvider`]: OpenAI-compatible
//! HTTP endpoints (Bearer auth, batched inputs, index-mapped vectors).
//!
//! Vocabulary (three names, one meaning each):
//!
//! * `EmbeddingBackend::Remote` is the transport.
//! * `EmbeddingProvider::name() == "remote"` is the same transport, used for
//!   cache namespacing (one-time miss on the `qwen` -> `remote` rename).
//! * `CatalogEntry.provider == "qwen"` is the model vendor (Alibaba Qwen),
//!   preserved as data alongside `reference`/`model`.
//!
//! Text models speak the OpenAI-compatible embeddings API (model, batched
//! inputs, index-mapped vectors, `dimensions`, `encoding_format: float`)
//! with a 60s default timeout and Bearer auth. The VL model additionally
//! validates images (jpeg/png/webp, ten-image cap, per-model byte cap),
//! base64-encodes them, and accepts the provider's `index` / `text_index` /
//! positional variants. Every failure names the model and never leaks the
//! API key; HTTP errors carry the provider code plus the parsed `Retry-After`
//! context. Hermetic tests drive these against loopback stub HTTP.

use std::collections::HashMap;
use std::time::Duration;

use async_trait::async_trait;

use crate::catalog::{CatalogEntry, EmbeddingBackend};
use crate::embeddings::{
    block_on_provider, check_embed_batch_output, validate_embed_batch, BatchEmbedding,
    EmbeddingError, EmbeddingProvider,
};

const DEFAULT_REMOTE_EMBEDDING_TIMEOUT: std::time::Duration =
    crate::timeouts::RemoteDefault::DURATION;
const REMOTE_VL_MAX_IMAGE_COUNT: usize = 10;

/// Construction options for remote providers.
#[derive(Debug, Clone, Default)]
pub struct RemoteTextOptions {
    pub api_key: Option<String>,
    pub endpoint: Option<String>,
    pub extra_headers: HashMap<String, String>,
    /// Override for the 60s default (tests use a short fuse).
    pub timeout: Option<std::time::Duration>,
}

/// Supported VL image formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteImageFormat {
    Jpeg,
    Png,
    Webp,
}

impl RemoteImageFormat {
    pub fn parse(format: &str) -> Result<Self, EmbeddingError> {
        match format.trim().to_lowercase().as_str() {
            "jpeg" | "jpg" => Ok(Self::Jpeg),
            "png" => Ok(Self::Png),
            "webp" => Ok(Self::Webp),
            _ => Err(EmbeddingError::RequestFailed(format!(
                "remote VL embedding model does not support image format (format={format})"
            ))),
        }
    }
}

/// One embeddable unit for the VL model. Image formats validate at embed
/// time (like the base input contract), not at construction.
#[derive(Debug, Clone)]
pub enum EmbedContent {
    Text(String),
    Image { data: Vec<u8>, format: String },
}

impl EmbedContent {
    pub fn image(data: Vec<u8>, format: &str) -> Result<Self, EmbeddingError> {
        Ok(Self::Image {
            data,
            format: format.to_string(),
        })
    }
}

/// Batch result (remote models never truncate: the server owns limits).
#[derive(Debug)]
pub struct RemoteEmbedResult {
    pub vectors: Vec<Vec<f32>>,
    pub truncated: Vec<usize>,
}

#[derive(Clone, Copy)]
struct RemoteTextSpec {
    reference: &'static str,
    model: &'static str,
    dimension: u32,
    max_batch_size: usize,
    max_input_tokens: usize,
    default_endpoint: &'static str,
}

impl TryFrom<&CatalogEntry> for RemoteTextSpec {
    type Error = EmbeddingError;

    fn try_from(entry: &CatalogEntry) -> Result<Self, Self::Error> {
        let invalid = |field: &str| {
            EmbeddingError::InvalidCatalogEntry(format!(
                "{} is not a remote text entry (missing {field})",
                entry.reference
            ))
        };
        if entry.backend != EmbeddingBackend::Remote || entry.kind != Some("text") {
            return Err(invalid("remote/text backend"));
        }
        Ok(Self {
            reference: entry.reference,
            model: entry.model,
            dimension: entry.dimension,
            max_batch_size: entry.max_batch_size,
            max_input_tokens: entry
                .max_input_tokens
                .ok_or_else(|| invalid("maxInputTokens"))?,
            default_endpoint: entry
                .default_endpoint
                .ok_or_else(|| invalid("defaultEndpoint"))?,
        })
    }
}

struct ResolvedRemoteConfig {
    api_key: String,
    endpoint: String,
    timeout: Duration,
}

/// Shared transport parts for remote providers (one home so text and VL
/// constructors cannot drift): pooled client plus cloned extra headers.
fn remote_shared_parts(
    options: &RemoteTextOptions,
) -> (reqwest::Client, std::collections::HashMap<String, String>) {
    (
        common_core::http::shared_http_client().clone(),
        options.extra_headers.clone(),
    )
}

fn resolve_remote_config(
    spec: &RemoteTextSpec,
    options: &RemoteTextOptions,
) -> Result<ResolvedRemoteConfig, EmbeddingError> {
    let api_key = options.api_key.as_deref().unwrap_or("").trim().to_string();
    if api_key.is_empty() {
        return Err(EmbeddingError::RequestFailed(format!(
            "remote text model {reference} requires an API key",
            reference = spec.reference
        )));
    }
    let endpoint = match options.endpoint.as_deref() {
        None => spec.default_endpoint.to_string(),
        Some(explicit) => {
            let trimmed = explicit.trim();
            if trimmed.is_empty() {
                return Err(EmbeddingError::RequestFailed(format!(
                    "remote text model {reference} requires an endpoint",
                    reference = spec.reference
                )));
            }
            trimmed.to_string()
        }
    };
    validate_endpoint(&endpoint)?;
    Ok(ResolvedRemoteConfig {
        api_key,
        endpoint,
        timeout: options.timeout.unwrap_or(DEFAULT_REMOTE_EMBEDDING_TIMEOUT),
    })
}

fn validate_endpoint(endpoint: &str) -> Result<(), EmbeddingError> {
    crate::url::validate_https_or_local_http(endpoint).map_err(Into::into)
}

/// Shared HTTP core for remote text models (OpenAI-compatible wire protocol).
#[derive(Debug)]
struct RemoteTextCore {
    spec_model: &'static str,
    reference: &'static str,
    dimension: u32,
    max_batch_size: usize,
    max_input_tokens: usize,
    api_key: String,
    endpoint: String,
    extra_headers: HashMap<String, String>,
    timeout: Duration,
    client: reqwest::Client,
}

impl RemoteTextCore {
    fn new(spec: RemoteTextSpec, options: &RemoteTextOptions) -> Result<Self, EmbeddingError> {
        let config = resolve_remote_config(&spec, options)?;
        let (client, extra_headers) = remote_shared_parts(options);
        Ok(Self {
            spec_model: spec.model,
            reference: spec.reference,
            dimension: spec.dimension,
            max_batch_size: spec.max_batch_size,
            max_input_tokens: spec.max_input_tokens,
            api_key: config.api_key,
            endpoint: config.endpoint,
            extra_headers,
            timeout: config.timeout,
            client,
        })
    }

    fn error(&self, suffix: &str) -> String {
        format!("remote text embedding (model={}) {suffix}", self.reference)
    }

    async fn embed_texts(&self, texts: &[String]) -> Result<RemoteEmbedResult, EmbeddingError> {
        validate_embed_batch(texts.len(), self.max_batch_size)?;
        if texts.is_empty() {
            return Err(EmbeddingError::RequestFailed(format!(
                "{}: Embedding requires at least one content item",
                self.error("")
            )));
        }
        for (index, text) in texts.iter().enumerate() {
            if text.trim().is_empty() {
                return Err(EmbeddingError::RequestFailed(format!(
                    "{}: Embedding text content must not be empty (model={} index={index})",
                    self.error(""),
                    self.reference
                )));
            }
        }
        let body = serde_json::json!({
            "model": self.spec_model,
            "input": texts,
            "dimensions": self.dimension,
            "encoding_format": "float",
        });
        let response = self.post(body).await?;
        let vectors = parse_text_vectors(
            &response,
            texts.len(),
            self.dimension as usize,
            self.reference,
        )?;
        Ok(RemoteEmbedResult {
            vectors,
            truncated: Vec::new(),
        })
    }

    async fn post(&self, body: serde_json::Value) -> Result<ProviderResponse, EmbeddingError> {
        let mut request = self.client.post(&self.endpoint).timeout(self.timeout);
        request = request.header("Authorization", format!("Bearer {}", self.api_key));
        request = request.header("Content-Type", "application/json");
        for (name, value) in &self.extra_headers {
            request = apply_extra_header(request, name, value, self.reference)?;
        }
        let response = request.json(&body).send().await.map_err(|error| {
            EmbeddingError::RequestFailed(format!(
                "remote text embedding request failed (model={} endpoint={} timeoutMs={}): {error}",
                self.reference,
                self.endpoint,
                self.timeout.as_millis()
            ))
        })?;
        let status = response.status().as_u16();
        let retry_after = read_retry_after(response.headers());
        let body: serde_json::Value = response.json().await.map_err(|error| {
            EmbeddingError::RequestFailed(format!(
                "remote text embedding response was not valid JSON (model={} status={status}): {error}",
                self.reference
            ))
        })?;
        Ok(ProviderResponse {
            status,
            retry_after,
            body,
        })
    }
}

struct ProviderResponse {
    status: u16,
    retry_after: Option<String>,
    body: serde_json::Value,
}

fn parse_text_vectors(
    response: &ProviderResponse,
    input_count: usize,
    dimension: usize,
    reference: &str,
) -> Result<Vec<Vec<f32>>, EmbeddingError> {
    let prefix = format!("remote text embedding (model={reference})");
    if !(200..300).contains(&response.status) {
        let provider = read_provider_error(&response.body);
        return Err(EmbeddingError::RequestFailed(format!(
            "{prefix} request returned an error ({}, status={}, retryAfterMs={}, providerCode={}, providerType={}, providerMessage={})",
            error_code(reference, "API_ERROR"),
            response.status,
            parse_retry_after(response.retry_after.as_deref())
                .map_or("none".to_string(), |millis| millis.to_string()),
            provider.code,
            provider.kind,
            provider.message
        )));
    }
    let data = response
        .body
        .get("data")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| {
            EmbeddingError::RequestFailed(format!(
                "{prefix} response did not include data (model={reference})"
            ))
        })?;
    let mut vectors: Vec<Option<Vec<f32>>> = vec![None; input_count];
    for item in data {
        let index = item
            .get("index")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| {
                EmbeddingError::RequestFailed(format!(
                    "{prefix} response included an invalid index (model={reference})"
                ))
            })?;
        if index as usize >= input_count {
            return Err(EmbeddingError::RequestFailed(format!(
                "{prefix} response index was out of range (model={reference} index={index} inputCount={input_count})"
            )));
        }
        if vectors[index as usize].is_some() {
            return Err(EmbeddingError::RequestFailed(format!(
                "{prefix} response duplicated index (model={reference} index={index})"
            )));
        }
        let embedding = item
            .get("embedding")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| {
                EmbeddingError::RequestFailed(format!(
                    "{prefix} response included an invalid embedding (model={reference} index={index})"
                ))
            })?;
        vectors[index as usize] = Some(parse_float_vector(embedding, reference)?);
    }
    vectors
        .into_iter()
        .enumerate()
        .map(|(i, vector)| {
            vector.ok_or_else(|| {
                EmbeddingError::RequestFailed(format!(
                    "{prefix} response missing vector for index {i} (model={reference})"
                ))
            })
        })
        .collect::<Result<Vec<_>, _>>()
        .and_then(|vectors| {
            for vector in &vectors {
                if vector.len() != dimension {
                    return Err(EmbeddingError::RequestFailed(format!(
                        "{prefix} response included a vector with the wrong dimension (model={reference})"
                    )));
                }
                if !vector.iter().all(|value| value.is_finite()) {
                    return Err(EmbeddingError::RequestFailed(format!(
                        "{prefix} response included a non-finite vector value (model={reference})"
                    )));
                }
            }
            Ok(vectors)
        })
}

fn parse_float_vector(
    values: &[serde_json::Value],
    reference: &str,
) -> Result<Vec<f32>, EmbeddingError> {
    values
        .iter()
        .map(|value| {
            value.as_f64().map(|number| number as f32).ok_or_else(|| {
                EmbeddingError::RequestFailed(format!(
                    "remote text embedding response included an invalid embedding (model={reference})"
                ))
            })
        })
        .collect()
}

struct ProviderError {
    code: String,
    kind: String,
    message: String,
}

/// Single home for provider-error normalization: both remote paths (text
/// and VL) delegate here, so the `code/type/message` vocabulary cannot
/// drift per model.
fn read_provider_error(body: &serde_json::Value) -> ProviderError {
    if let Some(error) = body.get("error").and_then(|error| error.as_object()) {
        return ProviderError {
            code: error
                .get("code")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown")
                .to_string(),
            kind: error
                .get("type")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown")
                .to_string(),
            message: error
                .get("message")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown")
                .to_string(),
        };
    }
    if body.is_object() {
        return ProviderError {
            code: body
                .get("code")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown")
                .to_string(),
            kind: "unknown".to_string(),
            message: body
                .get("message")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown")
                .to_string(),
        };
    }
    ProviderError {
        code: "unknown".to_string(),
        kind: "unknown".to_string(),
        message: "unknown".to_string(),
    }
}

/// Single home for `Retry-After` parsing (single import for both remote
/// paths): numeric seconds plus HTTP-date form. Past dates carry no retry
/// hint (return `None`, not `0`, to avoid tight loops).
fn parse_retry_after(value: Option<&str>) -> Option<u64> {
    let value = value?;
    if let Ok(seconds) = value.parse::<f64>() {
        if seconds.is_finite() && seconds >= 0.0 {
            return Some((seconds * 1000.0).round() as u64);
        }
    }
    // HTTP-date form: milliseconds until the named instant. Past dates
    // carry no retry hint (return `None`, not `0`, to avoid tight loops).
    if let Ok(instant) = httpdate::parse_http_date(value) {
        let now = std::time::SystemTime::now();
        return instant
            .duration_since(now)
            .ok()
            .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64);
    }
    None
}

/// Compat alias: pre-consolidation name for [`parse_retry_after`].
/// Kept so in-flight callers keep compiling; new code calls
/// [`parse_retry_after`] directly.
#[allow(dead_code)]
fn retry_after_ms(value: Option<&String>) -> Option<u64> {
    parse_retry_after(value.map(String::as_str))
}

/// Single home for `Retry-After` header extraction: both remote paths
/// (text and VL) delegate here so header naming cannot drift.
fn read_retry_after(headers: &reqwest::header::HeaderMap) -> Option<String> {
    headers
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
}

/// Validate one caller-supplied header without panicking: invalid names or
/// values fail closed as a request error, never a panic in `header()`.
fn apply_extra_header(
    request: reqwest::RequestBuilder,
    name: &str,
    value: &str,
    reference: &str,
) -> Result<reqwest::RequestBuilder, EmbeddingError> {
    use std::str::FromStr as _;
    let header_name = reqwest::header::HeaderName::from_str(name).map_err(|_| {
        EmbeddingError::RequestFailed(format!(
            "remote embedding invalid extra header name (model={reference})"
        ))
    })?;
    let header_value = reqwest::header::HeaderValue::from_str(value).map_err(|_| {
        EmbeddingError::RequestFailed(format!(
            "remote embedding invalid extra header value (model={reference} header={name})"
        ))
    })?;
    Ok(request.header(header_name, header_value))
}

fn error_code(reference: &str, suffix: &str) -> String {
    format!("remote text embedding model={reference} code={suffix}")
}

/// Remote text embedding provider: one OpenAI-compatible text embeddings
/// endpoint resolved from the catalog by `reference` (e.g.
/// `"qwen/text-embedding-v4"`).
///
/// The reference selects the model identity (model id, dimensions, batch
/// and token limits, default endpoint); the wire protocol is identical
/// for every entry, so one struct serves all remote text models.
#[derive(Debug)]
pub struct RemoteTextEmbedding {
    core: RemoteTextCore,
}

impl RemoteTextEmbedding {
    /// Resolve `reference` from the catalog and build the provider.
    pub fn new(reference: &str, options: &RemoteTextOptions) -> Result<Self, EmbeddingError> {
        let entry = crate::catalog::get_embedding_model_catalog_entry(reference)
            .ok_or_else(|| EmbeddingError::CatalogNotFound(reference.to_string()))?;
        let spec = RemoteTextSpec::try_from(entry)?;
        Ok(Self {
            core: RemoteTextCore::new(spec, options)?,
        })
    }

    pub async fn embed_texts(&self, texts: &[String]) -> Result<RemoteEmbedResult, EmbeddingError> {
        self.core.embed_texts(texts).await
    }

    #[must_use]
    pub fn max_batch_size(&self) -> usize {
        self.core.max_batch_size
    }

    #[must_use]
    pub fn max_input_tokens(&self) -> usize {
        self.core.max_input_tokens
    }

    #[must_use]
    pub fn endpoint(&self) -> &str {
        &self.core.endpoint
    }

    #[must_use]
    pub fn dimension(&self) -> u32 {
        self.core.dimension
    }
}

// ---------------------------------------------------------------------------
// VL model.
// ---------------------------------------------------------------------------

/// ---------------------------------------------------------------------------
/// VL model.
/// ---------------------------------------------------------------------------
struct RemoteVlSpec {
    reference: &'static str,
    model: &'static str,
    dimension: u32,
    max_batch_size: usize,
    max_image_bytes: u64,
    default_endpoint: &'static str,
}

impl TryFrom<&CatalogEntry> for RemoteVlSpec {
    type Error = EmbeddingError;

    fn try_from(entry: &CatalogEntry) -> Result<Self, Self::Error> {
        let invalid = |field: &str| {
            EmbeddingError::InvalidCatalogEntry(format!(
                "{} is not a remote VL entry (missing {field})",
                entry.reference
            ))
        };
        if entry.backend != EmbeddingBackend::Remote || entry.kind != Some("multimodal") {
            return Err(invalid("remote/multimodal backend"));
        }
        Ok(Self {
            reference: entry.reference,
            model: entry.model,
            dimension: entry.dimension,
            max_batch_size: entry.max_batch_size,
            max_image_bytes: entry
                .max_image_bytes
                .ok_or_else(|| invalid("maxImageBytes"))?,
            default_endpoint: entry
                .default_endpoint
                .ok_or_else(|| invalid("defaultEndpoint"))?,
        })
    }
}

/// Remote VL embedding provider (text + image inputs): one
/// OpenAI-compatible multimodal endpoint resolved from the catalog by
/// `reference`.
#[derive(Debug)]
pub struct RemoteVlEmbedding {
    reference: &'static str,
    model: &'static str,
    dimension: u32,
    max_batch_size: usize,
    max_image_bytes: u64,
    api_key: String,
    endpoint: String,
    extra_headers: HashMap<String, String>,
    timeout: Duration,
    client: reqwest::Client,
}

impl RemoteVlEmbedding {
    /// Resolve `reference` from the catalog and build the provider.
    pub fn new(reference: &str, options: &RemoteTextOptions) -> Result<Self, EmbeddingError> {
        let entry = crate::catalog::get_embedding_model_catalog_entry(reference)
            .ok_or_else(|| EmbeddingError::CatalogNotFound(reference.to_string()))?;
        let spec = RemoteVlSpec::try_from(entry)?;
        let api_key = options.api_key.as_deref().unwrap_or("").trim().to_string();
        if api_key.is_empty() {
            return Err(EmbeddingError::RequestFailed(
                "remote VL embedding model requires an API key".to_string(),
            ));
        }
        let endpoint = match options.endpoint.as_deref() {
            None => spec.default_endpoint.to_string(),
            Some(explicit) => {
                let trimmed = explicit.trim();
                if trimmed.is_empty() {
                    return Err(EmbeddingError::RequestFailed(
                        "remote VL embedding model requires an endpoint".to_string(),
                    ));
                }
                trimmed.to_string()
            }
        };
        validate_endpoint_vl(&endpoint)?;
        let (client, extra_headers) = remote_shared_parts(options);
        Ok(Self {
            reference: spec.reference,
            model: spec.model,
            dimension: spec.dimension,
            max_batch_size: spec.max_batch_size,
            max_image_bytes: spec.max_image_bytes,
            api_key,
            endpoint,
            extra_headers,
            timeout: options.timeout.unwrap_or(DEFAULT_REMOTE_EMBEDDING_TIMEOUT),
            client,
        })
    }

    pub async fn embed_contents(
        &self,
        contents: &[EmbedContent],
    ) -> Result<RemoteEmbedResult, EmbeddingError> {
        validate_embed_batch(contents.len(), self.max_batch_size)?;
        if contents.is_empty() {
            return Err(EmbeddingError::RequestFailed(
                "Embedding requires at least one content item".to_string(),
            ));
        }
        validate_vl_contents(self.reference, self.max_image_bytes, contents)?;
        let request_contents: Vec<serde_json::Value> = contents
            .iter()
            .map(|content| match content {
                EmbedContent::Text(text) => serde_json::json!({ "text": text }),
                EmbedContent::Image { data, .. } => serde_json::json!({
                    "image": base64_encode(data),
                }),
            })
            .collect();
        let body = serde_json::json!({
            "model": self.model,
            "input": { "contents": request_contents },
            "parameters": { "dimension": self.dimension },
        });
        let mut request = self.client.post(&self.endpoint).timeout(self.timeout);
        request = request.header("Authorization", format!("Bearer {}", self.api_key));
        request = request.header("Content-Type", "application/json");
        for (name, value) in &self.extra_headers {
            request = apply_extra_header(request, name, value, self.reference)?;
        }
        let response = request.json(&body).send().await.map_err(|error| {
            EmbeddingError::RequestFailed(format!(
                "remote VL embedding request failed (model={} endpoint={} timeoutMs={}): {error}",
                self.reference,
                self.endpoint,
                self.timeout.as_millis()
            ))
        })?;
        let status = response.status().as_u16();
        let retry_after = read_retry_after(response.headers());
        let body: serde_json::Value = response.json().await.map_err(|error| {
            EmbeddingError::RequestFailed(format!(
                "remote VL embedding response was not valid JSON (model={} status={status}): {error}",
                self.reference
            ))
        })?;
        if !(200..300).contains(&status) {
            let provider = read_provider_error(&body);
            return Err(EmbeddingError::RequestFailed(format!(
                "remote VL embedding request returned an error (model={} code={} status={status} retryAfterMs={} providerCode={} providerType={} providerMessage={})",
                self.reference,
                error_code(self.reference, "API_ERROR"),
                parse_retry_after(retry_after.as_deref())
                    .map_or("none".to_string(), |millis| millis.to_string()),
                provider.code,
                provider.kind,
                provider.message
            )));
        }
        let embeddings = body
            .get("output")
            .and_then(|output| output.get("embeddings"))
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| {
                EmbeddingError::RequestFailed(format!(
                    "remote VL embedding response did not include embeddings (model={})",
                    self.reference
                ))
            })?;
        let mut vectors: Vec<Option<Vec<f32>>> = vec![None; contents.len()];
        let mut seen: std::collections::HashSet<usize> = std::collections::HashSet::new();
        for (fallback, item) in embeddings.iter().enumerate() {
            let item = item.as_object().ok_or_else(|| {
                EmbeddingError::RequestFailed(format!(
                    "remote VL embedding response included an invalid embedding item (model={} index={fallback})",
                    self.reference
                ))
            })?;
            let index = read_embedding_index(item, fallback);
            if index >= contents.len() {
                return Err(EmbeddingError::RequestFailed(format!(
                    "remote VL embedding response index was out of range (model={} index={index} inputCount={})",
                    self.reference,
                    contents.len()
                )));
            }
            if !seen.insert(index) {
                return Err(EmbeddingError::RequestFailed(format!(
                    "remote VL embedding response duplicated index (model={} index={index})",
                    self.reference
                )));
            }
            let embedding = item
                .get("embedding")
                .and_then(serde_json::Value::as_array)
                .ok_or_else(|| {
                    EmbeddingError::RequestFailed(format!(
                        "remote VL embedding response included an invalid embedding (model={} index={index})",
                        self.reference
                    ))
                })?;
            vectors[index] = Some(parse_float_vector(embedding, self.reference)?);
        }
        let vectors = vectors
            .into_iter()
            .enumerate()
            .map(|(i, vector)| {
                vector.ok_or_else(|| {
                    EmbeddingError::RequestFailed(format!(
                        "remote VL embedding response missing vector for index {i} (model={})",
                        self.reference
                    ))
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        for vector in &vectors {
            if vector.len() != self.dimension as usize {
                return Err(EmbeddingError::RequestFailed(format!(
                    "remote VL embedding response included a vector with the wrong dimension (model={})",
                    self.reference
                )));
            }
        }
        Ok(RemoteEmbedResult {
            vectors,
            truncated: Vec::new(),
        })
    }
}

fn read_embedding_index(
    item: &serde_json::Map<String, serde_json::Value>,
    fallback: usize,
) -> usize {
    item.get("index")
        .and_then(serde_json::Value::as_u64)
        .map(|index| index as usize)
        .or_else(|| {
            item.get("text_index")
                .and_then(serde_json::Value::as_u64)
                .map(|index| index as usize)
        })
        .unwrap_or(fallback)
}

fn validate_vl_contents(
    reference: &str,
    max_image_bytes: u64,
    contents: &[EmbedContent],
) -> Result<(), EmbeddingError> {
    let mut images = 0;
    for (index, content) in contents.iter().enumerate() {
        match content {
            EmbedContent::Text(text) => {
                if text.trim().is_empty() {
                    return Err(EmbeddingError::RequestFailed(format!(
                        "Embedding text content must not be empty (model={reference} index={index})"
                    )));
                }
            }
            EmbedContent::Image { data, format } => {
                images += 1;
                if RemoteImageFormat::parse(format).is_err() {
                    return Err(EmbeddingError::RequestFailed(format!(
                        "remote VL embedding model does not support image format (model={reference} index={index} format={format})"
                    )));
                }
                if data.is_empty() {
                    return Err(EmbeddingError::RequestFailed(format!(
                        "Embedding image content must not be empty (model={reference} index={index})"
                    )));
                }
                if data.len() as u64 > max_image_bytes {
                    return Err(EmbeddingError::RequestFailed(format!(
                        "Embedding image content exceeds model limit (model={reference} index={index})"
                    )));
                }
            }
        }
    }
    if images > REMOTE_VL_MAX_IMAGE_COUNT {
        return Err(EmbeddingError::RequestFailed(format!(
            "remote VL embedding image count exceeds model limit (model={reference} imageCount={images} maxImageCount={REMOTE_VL_MAX_IMAGE_COUNT})"
        )));
    }
    Ok(())
}

/// VL endpoint validation delegates to the shared text-path validator:
/// same URL contract, one home for the error mapping.
fn validate_endpoint_vl(endpoint: &str) -> Result<(), EmbeddingError> {
    validate_endpoint(endpoint)
}

fn base64_encode(bytes: &[u8]) -> String {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    STANDARD.encode(bytes)
}

/// ---------------------------------------------------------------------------
// EmbeddingProvider impls (document purpose; remote models never truncate).
// ---------------------------------------------------------------------------
/// ---------------------------------------------------------------------------
/// EmbeddingProvider impls (document purpose; remote models never truncate).
/// ---------------------------------------------------------------------------
fn remote_batch(result: RemoteEmbedResult, dimension: u32) -> (BatchEmbedding, Vec<usize>) {
    (
        BatchEmbedding {
            flat: result.vectors.iter().flatten().copied().collect(),
            count: result.vectors.len(),
            dims: dimension as usize,
        },
        result.truncated,
    )
}

#[async_trait]
impl EmbeddingProvider for RemoteTextEmbedding {
    fn name(&self) -> &'static str {
        "remote"
    }

    fn dimensions(&self) -> u32 {
        self.core.dimension
    }

    fn embed(&self, text: &str) -> Result<Vec<f32>, EmbeddingError> {
        Ok(
            block_on_provider(self.core.embed_texts(&[text.to_string()]))?
                .vectors
                .into_iter()
                .next()
                .unwrap_or_default(),
        )
    }

    fn embed_batch(&self, texts: &[&str]) -> Result<BatchEmbedding, EmbeddingError> {
        Ok(self.embed_batch_with_truncation(texts)?.0)
    }

    fn embed_batch_with_truncation(
        &self,
        texts: &[&str],
    ) -> Result<(BatchEmbedding, Vec<usize>), EmbeddingError> {
        let owned: Vec<String> = texts.iter().map(ToString::to_string).collect();
        let result = block_on_provider(self.core.embed_texts(&owned))?;
        check_embed_batch_output(
            &BatchEmbedding {
                flat: result.vectors.iter().flatten().copied().collect(),
                count: result.vectors.len(),
                dims: self.core.dimension as usize,
            },
            texts.len(),
            self.core.dimension as usize,
            &result.truncated,
        )?;
        Ok(remote_batch(result, self.core.dimension))
    }
}

#[async_trait]
impl EmbeddingProvider for RemoteVlEmbedding {
    fn name(&self) -> &'static str {
        "remote"
    }

    fn dimensions(&self) -> u32 {
        self.dimension
    }

    fn embed(&self, text: &str) -> Result<Vec<f32>, EmbeddingError> {
        Ok(
            block_on_provider(self.embed_contents(&[EmbedContent::Text(text.to_string())]))?
                .vectors
                .into_iter()
                .next()
                .unwrap_or_default(),
        )
    }

    fn embed_batch(&self, texts: &[&str]) -> Result<BatchEmbedding, EmbeddingError> {
        Ok(self.embed_batch_with_truncation(texts)?.0)
    }

    fn embed_batch_with_truncation(
        &self,
        texts: &[&str],
    ) -> Result<(BatchEmbedding, Vec<usize>), EmbeddingError> {
        let contents: Vec<EmbedContent> = texts
            .iter()
            .map(|text| EmbedContent::Text((*text).to_string()))
            .collect();
        let result = block_on_provider(self.embed_contents(&contents))?;
        check_embed_batch_output(
            &BatchEmbedding {
                flat: result.vectors.iter().flatten().copied().collect(),
                count: result.vectors.len(),
                dims: self.dimension as usize,
            },
            texts.len(),
            self.dimension as usize,
            &result.truncated,
        )?;
        Ok(remote_batch(result, self.dimension))
    }
}
