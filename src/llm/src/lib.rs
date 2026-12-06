#![forbid(unsafe_code)]

//! fluent-llm: distribution facade over three owned subsystems.
//!
//! Subsystems: (1) `decision` policy; (2) inference payload
//! (`embeddings`, `gguf`, `remote`); (3) distribution
//! (`artifact`/`artifact_*`, `protocol`, `client`).
//! Allowed direction: subsystems depend only on shared leaves
//! (`cache`, `url`, `anonymize`, `pii_patterns`, `protocol`,
//! `bounds`, `neutral`, `tool`, `surface`, `metadata`, `openai`,
//! `parse`) plus `decision -> client`; never laterally
//! (`decision` must not import payload/distribution internals,
//! payload must not import `decision`/`artifact*`/`decomposer`,
//! `artifact_*` must not import
//! `decision`/`embeddings`/`decomposer`).
//! Pinned by `tests/subsystem_boundary.rs`; all re-exports below
//! stay additive for backward compatibility.

pub mod anonymize;
pub mod artifact;
pub mod artifact_download;
pub mod artifact_error;
pub mod artifact_lock;
pub mod artifact_progress;
pub mod artifact_resolve;
pub mod backend;
pub mod bounds;
pub mod cache;
pub mod catalog;
pub mod chat_transport;
pub mod client;
pub mod constants;
pub mod context_packer;
pub mod cursor;
pub mod dag_match;
pub mod decider;
pub mod decision;
pub mod decomposer;
pub mod embeddings;
pub mod factory;
/// Local weight loading (GGUF metadata plus runtime): built only with
/// the `local-inference` feature. The OpenAI-compatible remote
/// endpoint stays the default inference path.
#[cfg(feature = "local-inference")]
pub mod gguf;
pub mod grants;
pub mod http_class;
pub mod llm_queue;
pub mod match_;
pub mod metadata;
pub mod neutral;
/// Local fleet config surface: only with `local-inference`.
#[cfg(feature = "local-inference")]
pub mod onnx_config;
/// Local session error type: only with `local-inference`.
#[cfg(feature = "local-inference")]
pub mod onnx_error;
/// Local session registry: only with `local-inference`.
#[cfg(feature = "local-inference")]
pub mod onnx_session;
pub mod openai;
pub mod parse;
pub mod pii_calibration;
pub mod pii_label;
pub mod pii_patterns;
pub mod prompt;
pub mod protocol;
pub mod purpose;
pub mod remote;
pub mod resolution;
pub mod roles;
pub mod runtime;
pub mod sse;
pub mod supervised;
pub mod surface;
pub mod telemetry;
pub mod testutil;
pub mod thinking;
pub mod timeouts;
pub mod tokens;
pub mod tool;
pub mod url;

// Re-export the LLM protocol + queue types from the owned `protocol` module
// so existing
// `use fluent_llm::{LlmConfig, LlmError, ...}` paths keep working unchanged.
pub use protocol::{ChatMessage, LlmConfig, LlmError, LlmQueueConfig, LlmRequestQueue, LlmTask};
pub use remote::{
    EmbedContent, RemoteEmbedResult, RemoteImageFormat, RemoteTextEmbedding, RemoteTextOptions,
    RemoteVlEmbedding,
};
pub use resolution::{
    EMBEDDING_ENVIRONMENT_VARIABLE, ResolveEmbeddingReferenceOptions, resolve_embedding_reference,
};
pub use roles::{ChatRole, RoleParseError};

pub use anonymize::{
    MAX_REVIEW_VALUE_CHARS, ReviewAudit, ReviewAuditSink, ReviewGate, ReviewRefusal,
    SpanValidationError, ValidatedSpans, anonymize, anonymize_with_review, apply_redactions,
    apply_redactions_strict, build_anonymize_map, find_redaction_spans, review_redactions,
};
pub use artifact::{
    ArtifactBody, ArtifactDownloadError, ArtifactError, ArtifactFetchError, ArtifactFetchResponse,
    ArtifactFetcher, ArtifactTimeouts, DownloadProgressReporter, EmbeddingProgress, FailureKind,
    ModelArtifact, ModelArtifactDownloadProgress, ModelArtifactSource, ReqwestArtifactFetcher,
    ResolveArtifactsOptions, ResolvedModelArtifacts, SourceKind, model_artifact_url,
    resolve_model_artifacts, snapshot_fingerprint, snapshot_lock_path, snapshot_marker_path,
};
pub use artifact_lock::{
    ArtifactCacheLock, LockError, LockOptions, acquire_artifact_cache_lock, local_hostname,
};
pub use backend::{
    BackendCaps, BackendError, BackendLoader, ContextProfile, DEFAULT_CONTEXT_GROUP,
    InferenceBackend, InferenceCapability, InferenceRegistry, NamedContexts, Readiness,
    WellKnownBackend, WellKnownBackendParseError,
};
pub use catalog::{
    ArtifactMirror, ArtifactSources, CatalogEntry, DEFAULT_LOCAL_EMBEDDING,
    DEFAULT_REMOTE_TEXT_EMBEDDING_ENDPOINT, DEFAULT_REMOTE_VL_EMBEDDING_ENDPOINT,
    EMBEDDING_MODEL_CATALOG, EmbeddingBackend, PinnedArtifact, get_embedding_model_catalog_entry,
    list_embedding_models,
};
pub use chat_transport::ChatTransport;
pub use client::{
    ChatBackend, LlmClient, block_on, block_on_blocking_thread, block_on_checked,
    block_on_shared, chat_complete_http, extract_comment_tag, is_blank_or_plausible,
    is_malformed_response, model_name, strip_preamble,
};
pub use constants::MAX_EMBEDDING_DIMENSIONS;
pub use context_packer::ContextPacker;
pub use decider::Decider;
pub use decomposer::{Decomposer, DecomposerConfig, LocalDecomposer};
#[cfg(feature = "sqlite")]
pub use embeddings::SqliteEmbeddingStore;
pub use embeddings::{
    BatchEmbedding, CachedEmbeddingProvider, DEFAULT_CACHE_LIMIT, EmbeddingError,
    EmbeddingProvider, EmbeddingStore, MemoryEmbeddingStore, NoopEmbedding, OllamaEmbedding,
    OpenAiEmbedding, OpenAiEmbeddingConfig, check_embed_batch_output, create_embedding_provider,
    validate_embed_batch,
};
pub use factory::{
    CreateModelOptions, EmbeddingIdentity, RebuildField, RebuildMismatch, create_embedding_model,
    require_compatible_embedding,
};
#[cfg(feature = "local-inference")]
pub use gguf::{
    Device, EmbedPurpose, GgufArtifactRequest, GgufArtifactResolver, GgufContextOptions,
    GgufDependencies, GgufEmbedResult, GgufEmbedding, GgufEmbeddingContext, GgufFormat,
    GgufLlamaInstance, GgufModel, GgufModelOptions, GgufModelSpec, GgufResolvedArtifacts,
    GgufRuntimeLoader, GgufRuntimeModule, GpuSelection, ProductionGgufResolver, UnboundGgufRuntime,
};
pub use grants::{
    ElicitationDecision, ElicitationRequest, Elicitor, GrantError, REMOTE_EMBEDDING_CAPABILITY,
    RemoteAuthorization, RemoteEmbeddingAuthorizationStore, RemoteEmbeddingTarget,
    RemoteEmbeddingWorkspaceGrant, ensure_remote_embedding_authorized,
};
pub use http_class::{FailureClass, HttpClass, classify_http_status};
pub use neutral::{
    EntityLinkScorer, OverlayContribution, OverlayError, PiiError, PiiSpan, PiiSpanDetector,
    RegexPiiDetector, Residual, ResidualKind, ResidualOverlay, RouteLabel, ScopedRegexPiiDetector,
};
#[cfg(feature = "local-inference")]
pub use onnx_config::{
    AnnotationHeads, AnnotationLabels, LlmIo, OnnxConfig, OnnxFleetConfig, OnnxInstanceProfile,
    OnnxRole, OnnxRoleConfig, OnnxTask, Quant, ResidencyPolicy,
};
#[cfg(feature = "local-inference")]
pub use onnx_error::OrtError;
#[cfg(feature = "local-inference")]
pub use onnx_session::{OrtSessionRegistry, ResidencyReportEntry, SessionHandle, SessionLoader};
pub use parse::{
    JsonParseError, parse_json_response, parse_rerank_output, parse_typed, repair_json,
    strip_json_fence,
};
pub use pii_label::{PiiLabel, PiiLabelParseError};
pub use pii_patterns::{PatternSet, PolicySet, ScoredSpan};
pub use runtime::{
    ContextLifecycle, EvictionPolicy, LlmContext, LlmKVCache, LlmResidencyEngine, LlmResidencyRow,
    LlmRuntime, LlmRuntimeError, LlmWeights, MemoryPool, ResidencyState, ResidencyStateParseError,
    ResidencyView, SnapshotMeta, WeightsLifecycle, WeightsTelemetry,
};
pub use telemetry::{
    AuditKind, AuditSink, FeatureName, FnAuditSink, NoopSink, ProviderCategory, TelemetryEvent,
    TelemetrySink, ToolName, TracingSink, emit_audit,
};
pub use thinking::{StreamingThinkFilter, strip_think_block, strip_thinking_blocks};
pub use timeouts::{PerAttemptTimeout, RemoteDefault, TotalBudget};
