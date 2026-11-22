//! Pinned model-artifact plane: cache-first, integrity-checked snapshot
//! resolution with Hugging Face → ModelScope fallback.
//!
//! Resolution never trusts a partial download: every artifact is streamed to
//! a unique `.part-*` file, hashed on the fly, size-capped, and atomically
//! renamed only after its sha256 matches the catalog pin. A fingerprint
//! completion marker (`.guidance-artifacts-<fp>.complete`) short-circuits
//! re-hashing; a directory lock serializes concurrent writers for one
//! snapshot. Network access goes through the injected [`ArtifactFetcher`]
//! seam, so hermetic tests serve stub mirrors.

use std::collections::HashMap;
use std::fmt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};

use async_trait::async_trait;

use crate::artifact_lock::LockOptions;

use super::artifact_download::{download_source_snapshot, safe_local_path};
use super::artifact_resolve::{
    create_source_manifest, normalize_options, validate_snapshot,
    write_complete_marker_best_effort, NormalizedOptions, SourceManifest,
};

pub use super::artifact_progress::{DownloadProgressReporter, EmbeddingProgress};
pub use super::artifact_resolve::{snapshot_fingerprint, snapshot_lock_path, snapshot_marker_path};

/// Where an artifact snapshot may come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourceKind {
    HuggingFace,
    ModelScope,
}

impl fmt::Display for SourceKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HuggingFace => write!(formatter, "huggingface"),
            Self::ModelScope => write!(formatter, "modelscope"),
        }
    }
}

/// Hook receiving the verified-missing artifact plan before downloading.
pub type DownloadPlanHook<'a> = &'a (dyn Fn(&[ModelArtifact]) + Send + Sync);
/// Hook receiving per-artifact byte progress.
pub type ArtifactProgressHook<'a> = &'a (dyn Fn(ModelArtifactDownloadProgress) + Send + Sync);
/// Hook receiving the mirror-fallback warning.
pub type FallbackHook<'a> = &'a (dyn Fn(&str) + Send + Sync);

/// One download source: mirror coordinates plus the local cache layout.
#[derive(Debug, Clone)]
pub struct ModelArtifactSource {
    pub kind: SourceKind,
    pub repo: String,
    pub revision: String,
    pub cache_directory: PathBuf,
    /// Maps a remote artifact path to a path relative to `cache_directory`.
    pub local_paths: HashMap<String, String>,
}

/// One pinned file inside a snapshot.
#[derive(Debug, Clone)]
pub struct ModelArtifact {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

/// Per-artifact download progress event.
#[derive(Debug, Clone)]
pub struct ModelArtifactDownloadProgress {
    pub model: String,
    pub source: SourceKind,
    pub artifact: String,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
}

/// A resolved, integrity-checked local snapshot.
#[derive(Debug, Clone)]
pub struct ResolvedModelArtifacts {
    pub source: ModelArtifactSource,
    pub directory: String,
    /// Absolute local paths keyed by remote artifact path.
    pub paths: HashMap<String, String>,
}

/// Error taxonomy lives in `artifact_error` (single home); re-exported here.
pub use crate::artifact_error::{ArtifactDownloadError, ArtifactError, FailureKind};

// ---------------------------------------------------------------------------
// Fetch seam (network boundary; stub mirrors in tests).
// ---------------------------------------------------------------------------

/// One fetched response: status line plus a streaming body.
pub struct ArtifactFetchResponse {
    pub status: u16,
    pub status_text: String,
    pub retry_after: Option<String>,
    pub body: Box<dyn ArtifactBody>,
}

/// Fetch-level failures (mapped to [`FailureKind`] by the downloader).
#[derive(Debug)]
pub enum ArtifactFetchError {
    Network(String),
    Cancelled,
}

/// Streaming response body: each call yields the next chunk.
#[async_trait]
pub trait ArtifactBody: Send {
    async fn next_chunk(&mut self) -> Option<Result<Vec<u8>, ArtifactFetchError>>;
}

/// Injectable HTTP boundary for artifact downloads.
#[async_trait]
pub trait ArtifactFetcher: Send + Sync {
    async fn fetch(&self, url: &str) -> Result<ArtifactFetchResponse, ArtifactFetchError>;
}

/// Production fetcher over `reqwest`, adapting `chunk()` to the body seam.
pub struct ReqwestArtifactFetcher {
    client: reqwest::Client,
}

impl ReqwestArtifactFetcher {
    #[must_use]
    pub fn new() -> Self {
        Self {
            client: reqwest::Client::new(),
        }
    }
}

impl Default for ReqwestArtifactFetcher {
    fn default() -> Self {
        Self::new()
    }
}

struct ReqwestArtifactBody {
    response: reqwest::Response,
}

#[async_trait]
impl ArtifactBody for ReqwestArtifactBody {
    async fn next_chunk(&mut self) -> Option<Result<Vec<u8>, ArtifactFetchError>> {
        match self.response.chunk().await {
            Ok(Some(bytes)) => Some(Ok(bytes.to_vec())),
            Ok(None) => None,
            Err(error) => Some(Err(ArtifactFetchError::Network(error.to_string()))),
        }
    }
}

#[async_trait]
impl ArtifactFetcher for ReqwestArtifactFetcher {
    async fn fetch(&self, url: &str) -> Result<ArtifactFetchResponse, ArtifactFetchError> {
        let response = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|error| ArtifactFetchError::Network(error.to_string()))?;
        let status = response.status().as_u16();
        let status_text = response
            .status()
            .canonical_reason()
            .unwrap_or("")
            .to_string();
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        Ok(ArtifactFetchResponse {
            status,
            status_text,
            retry_after,
            body: Box::new(ReqwestArtifactBody { response }),
        })
    }
}

// ---------------------------------------------------------------------------
// Options.
// ---------------------------------------------------------------------------

/// Network deadlines. The read-idle deadline resets after every chunk;
/// there is deliberately no total deadline.
#[derive(Debug, Clone, Copy)]
/// ---------------------------------------------------------------------------
/// Options.
/// ---------------------------------------------------------------------------
/// Network deadlines. The read-idle deadline resets after every chunk;
/// there is deliberately no total deadline.
pub struct ArtifactTimeouts {
    pub response_header_ms: u64,
    pub read_idle_ms: u64,
}

impl Default for ArtifactTimeouts {
    fn default() -> Self {
        Self {
            response_header_ms: 10_000,
            read_idle_ms: 30_000,
        }
    }
}

pub struct ResolveArtifactsOptions<'a> {
    pub model: &'a str,
    pub sources: Vec<ModelArtifactSource>,
    pub artifacts: Vec<ModelArtifact>,
    pub on_progress: Option<ArtifactProgressHook<'a>>,
    pub on_download_plan: Option<DownloadPlanHook<'a>>,
    pub on_fallback: Option<FallbackHook<'a>>,
    pub fetcher: &'a dyn ArtifactFetcher,
    pub timeouts: ArtifactTimeouts,
    pub lock: LockOptions,
}

// ---------------------------------------------------------------------------
// Entry point.
// ---------------------------------------------------------------------------

/// Resolve a complete, integrity-checked local artifact snapshot.
///
/// Every source's cache is checked before any network request, so a complete
/// mirror snapshot never triggers a doomed primary download. Sources always
/// run Hugging Face first regardless of input order.
pub async fn resolve_model_artifacts(
    options: &ResolveArtifactsOptions<'_>,
) -> Result<ResolvedModelArtifacts, ArtifactError> {
    let normalized = normalize_options(options)?;
    let manifests: HashMap<SourceKind, SourceManifest> = normalized
        .sources
        .iter()
        .map(|source| -> Result<_, ArtifactError> {
            Ok((
                source.kind,
                create_source_manifest(&normalized.model, source, &normalized.artifacts)?,
            ))
        })
        .collect::<Result<_, _>>()?;

    for source in &normalized.sources {
        let manifest = &manifests[&source.kind];
        if validate_snapshot(&normalized.model, source, &normalized.artifacts, manifest)? {
            write_complete_marker_best_effort(
                &normalized.model,
                source,
                &normalized.artifacts,
                manifest,
            );
            return Ok(resolved_result(source, manifest));
        }
    }

    let mut primary_error: Option<ArtifactDownloadError> = None;
    let mut warned = false;
    for (index, source) in normalized.sources.iter().enumerate() {
        let manifest = &manifests[&source.kind];
        match download_source_snapshot(&normalized, source, manifest).await {
            Ok(()) => return Ok(resolved_result(source, manifest)),
            Err(error) => {
                if index == 0 {
                    primary_error = Some(error.clone());
                }
                let Some(_next) = normalized.sources.get(index + 1) else {
                    return Err(final_error(&normalized.model, primary_error, index, error));
                };
                if !error.fallback_allowed() {
                    return Err(final_error(&normalized.model, primary_error, index, error));
                }
                if !warned {
                    warned = true;
                    invoke_fallback_callback(
                        normalized.on_fallback,
                        &format!(
                            "Hugging Face download failed for {}; falling back to ModelScope.",
                            normalized.model
                        ),
                        source,
                    )?;
                }
                if index > 0 {
                    let primary = primary_error
                        .take()
                        .expect("primary error recorded at index 0");
                    return Err(ArtifactError::Resolution {
                        model: normalized.model.clone(),
                        primary: Box::new(primary),
                        fallback: Box::new(error),
                    });
                }
            }
        }
    }

    Err(ArtifactDownloadError {
        message: format!("No artifact source is available for {}", normalized.model),
        kind: FailureKind::InvalidInput,
        source: None,
        artifact: None,
        status: None,
    }
    .into())
}
#[must_use]
fn final_error(
    model: &str,
    primary_error: Option<ArtifactDownloadError>,
    index: usize,
    error: ArtifactDownloadError,
) -> ArtifactError {
    if index > 0 {
        if let Some(primary) = primary_error {
            return ArtifactError::Resolution {
                model: model.to_string(),
                primary: Box::new(primary),
                fallback: Box::new(error),
            };
        }
    }
    ArtifactError::Download(error)
}

// ---------------------------------------------------------------------------
// URLs.
// ---------------------------------------------------------------------------

/// Canonical download URL for one artifact from one mirror.
#[must_use]
/// ---------------------------------------------------------------------------
/// URLs.
/// ---------------------------------------------------------------------------
/// Canonical download URL for one artifact from one mirror.
pub fn model_artifact_url(source: &ModelArtifactSource, artifact_path: &str) -> String {
    let base = match source.kind {
        SourceKind::HuggingFace => "https://huggingface.co",
        SourceKind::ModelScope => "https://modelscope.cn/models",
    };
    format!(
        "{}/{}/resolve/{}/{}",
        base,
        encode_path(&source.repo),
        percent_encode_segment(&source.revision),
        encode_path(artifact_path)
    )
}
#[must_use]
fn encode_path(path: &str) -> String {
    path.replace('\\', "/")
        .split('/')
        .map(percent_encode_segment)
        .collect::<Vec<_>>()
        .join("/")
}
#[must_use]
fn percent_encode_segment(segment: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if matches!(byte, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push('%');
            encoded.push(HEX[(byte >> 4) as usize] as char);
            encoded.push(HEX[(byte & 15) as usize] as char);
        }
    }
    encoded
}

// ---------------------------------------------------------------------------
// Resolved snapshot view (absolute paths; no filesystem access).
// ---------------------------------------------------------------------------
/// ---------------------------------------------------------------------------
/// Resolved snapshot view (absolute paths; no filesystem access).
/// ---------------------------------------------------------------------------
#[must_use]
fn resolved_result(
    source: &ModelArtifactSource,
    manifest: &SourceManifest,
) -> ResolvedModelArtifacts {
    let root = absolute_dir(&source.cache_directory);
    ResolvedModelArtifacts {
        source: source.clone(),
        directory: root.clone(),
        paths: manifest
            .local_paths
            .iter()
            .map(|(artifact, local)| {
                (
                    artifact.clone(),
                    safe_local_path(&source.cache_directory, local)
                        .unwrap_or_else(|_| PathBuf::from(local)),
                )
            })
            .map(|(artifact, path)| (artifact, path.to_string_lossy().into_owned()))
            .collect(),
    }
}
#[must_use]
fn absolute_dir(path: &Path) -> String {
    if path.is_absolute() {
        return path.to_string_lossy().into_owned();
    }
    match std::env::current_dir() {
        Ok(current) => current.join(path).to_string_lossy().into_owned(),
        Err(_) => path.to_string_lossy().into_owned(),
    }
}

// ---------------------------------------------------------------------------
// Callbacks (panics become local `callback` failures, never fallback).
// ---------------------------------------------------------------------------

/// ---------------------------------------------------------------------------
/// Callbacks (panics become local `callback` failures, never fallback).
/// ---------------------------------------------------------------------------
pub(crate) fn invoke_download_plan_callback(
    options: &NormalizedOptions<'_>,
    missing: &[ModelArtifact],
) -> Result<(), ArtifactDownloadError> {
    let Some(callback) = options.on_download_plan else {
        return Ok(());
    };
    match catch_unwind(AssertUnwindSafe(|| callback(missing))) {
        Ok(()) => Ok(()),
        Err(_) => Err(ArtifactDownloadError {
            message: format!("Model download plan callback failed for {}", options.model),
            kind: FailureKind::Callback,
            source: None,
            artifact: None,
            status: None,
        }),
    }
}

pub(crate) fn invoke_progress_callback(
    options: &NormalizedOptions<'_>,
    source: &ModelArtifactSource,
    artifact: &ModelArtifact,
    downloaded_bytes: u64,
) -> Result<(), ArtifactDownloadError> {
    let Some(callback) = options.on_progress else {
        return Ok(());
    };
    let event = ModelArtifactDownloadProgress {
        model: options.model.clone(),
        source: source.kind,
        artifact: artifact.path.clone(),
        downloaded_bytes,
        total_bytes: artifact.size,
    };
    match catch_unwind(AssertUnwindSafe(|| callback(event))) {
        Ok(()) => Ok(()),
        Err(_) => Err(ArtifactDownloadError {
            message: format!("Artifact progress callback failed for {}", options.model),
            kind: FailureKind::Callback,
            source: Some(source.kind),
            artifact: Some(artifact.path.clone()),
            status: None,
        }),
    }
}

pub(crate) fn invoke_fallback_callback(
    callback: Option<FallbackHook<'_>>,
    message: &str,
    source: &ModelArtifactSource,
) -> Result<(), ArtifactDownloadError> {
    let Some(callback) = callback else {
        return Ok(());
    };
    match catch_unwind(AssertUnwindSafe(|| callback(message))) {
        Ok(()) => Ok(()),
        Err(_) => Err(ArtifactDownloadError {
            message: "Artifact fallback warning callback failed".to_string(),
            kind: FailureKind::Callback,
            source: Some(source.kind),
            artifact: None,
            status: None,
        }),
    }
}

impl From<ArtifactDownloadError> for ArtifactError {
    fn from(error: ArtifactDownloadError) -> Self {
        Self::Download(error)
    }
}
