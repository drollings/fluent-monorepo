//! Catalog-backed embedding-model factory plus the index-compatibility rule.
//!
//! One reference selects exactly one backend — the sanctioned per-model-slot
//! narrowing: backends are never fanned out, and the query path never sees
//! this dispatch (fuse-always applies downstream). Unknown references miss
//! the catalog; catalogued backends without a constructor here (ONNX,
//! static) report as unwired — their session owners bind them at the daemon
//! layer. Remote construction stays grant-free by design: authorization is
//! enforced by the [`crate::grants`] gate before first use, never here.
//!
//! Rebuild policy: an existing index is reusable unless the model identity
//! (provider/model/dimension/metric) or the endpoint changed. API keys and
//! devices never participate — rotating a key or switching devices must not
//! invalidate vectors.

use std::collections::HashMap;
use std::path::PathBuf;
#[cfg(feature = "local-inference")]
use std::sync::Arc;

use crate::catalog::{EmbeddingBackend, get_embedding_model_catalog_entry};
use crate::embeddings::{EmbeddingError, EmbeddingProvider};
/// Local weight construction: only with `local-inference`. Without it
/// the LlamaCpp arm below reports unwired (same as ONNX/static).
#[cfg(feature = "local-inference")]
use crate::gguf::{
    Device, GgufDependencies, GgufEmbedding, GgufModelOptions, ProductionGgufResolver,
    UnboundGgufRuntime,
};
use crate::remote::{RemoteTextEmbedding, RemoteTextOptions, RemoteVlEmbedding};

/// Factory inputs. Only the selected backend reads its own fields: `api_key`
/// / `endpoint` feed remote endpoints, `model_cache_dir` / `device` feed
/// local GGUF.
#[derive(Debug, Clone, Default)]
pub struct CreateModelOptions {
    pub api_key: Option<String>,
    pub endpoint: Option<String>,
    pub model_cache_dir: Option<PathBuf>,
    pub device: Option<String>,
    pub timeout: Option<std::time::Duration>,
    pub extra_headers: HashMap<String, String>,
}

/// Build the single provider for one catalog reference.
pub fn create_embedding_model(
    reference: &str,
    options: &CreateModelOptions,
) -> Result<Box<dyn EmbeddingProvider>, EmbeddingError> {
    let entry = get_embedding_model_catalog_entry(reference)
        .ok_or_else(|| EmbeddingError::CatalogNotFound(reference.to_string()))?;
    match entry.backend {
        EmbeddingBackend::LlamaCpp => {
            #[cfg(feature = "local-inference")]
            {
                let device = match options.device.as_deref() {
                    None => Device::Cpu,
                    Some(device) => Device::parse(device).ok_or_else(|| {
                        EmbeddingError::InvalidDevice(format!(
                            "unknown device '{device}' for {reference}"
                        ))
                    })?,
                };
                Ok(Box::new(GgufEmbedding::new(
                    entry,
                    GgufModelOptions {
                        model_cache_dir: options.model_cache_dir.clone(),
                        device,
                    },
                    GgufDependencies {
                        loader: Arc::new(UnboundGgufRuntime),
                        resolver: Arc::new(ProductionGgufResolver::new()),
                    },
                )?))
            }
            #[cfg(not(feature = "local-inference"))]
            {
                Err(EmbeddingError::BackendNotWired {
                    reference: reference.to_string(),
                    backend: "llama-cpp",
                })
            }
        }
        EmbeddingBackend::Remote => {
            let remote_options = RemoteTextOptions {
                api_key: options.api_key.clone(),
                endpoint: options.endpoint.clone(),
                extra_headers: options.extra_headers.clone(),
                timeout: options.timeout,
            };
            if entry.kind == Some("multimodal") {
                return Ok(Box::new(RemoteVlEmbedding::new(
                    reference,
                    &remote_options,
                )?));
            }
            match entry.model {
                "text-embedding-v4" | "qwen3.7-text-embedding" => Ok(Box::new(
                    RemoteTextEmbedding::new(reference, &remote_options)?,
                )),
                _ => Err(EmbeddingError::BackendNotWired {
                    reference: reference.to_string(),
                    backend: "remote",
                }),
            }
        }
        EmbeddingBackend::Model2Vec => Err(EmbeddingError::BackendNotWired {
            reference: reference.to_string(),
            backend: "model2vec",
        }),
        EmbeddingBackend::TransformersJs => Err(EmbeddingError::BackendNotWired {
            reference: reference.to_string(),
            backend: "transformers-js",
        }),
    }
}

// ---------------------------------------------------------------------------
// Index compatibility: rebuild iff model identity or endpoint changed.
// ---------------------------------------------------------------------------

/// Stored model identity for one index. Keys and devices are deliberately
/// absent: they never invalidate vectors.
#[derive(Debug, Clone, PartialEq, Eq)]
/// ---------------------------------------------------------------------------
/// Index compatibility: rebuild iff model identity or endpoint changed.
/// ---------------------------------------------------------------------------
/// Stored model identity for one index. Keys and devices are deliberately
/// absent: they never invalidate vectors.
pub struct EmbeddingIdentity {
    pub provider: String,
    pub model: String,
    pub dimension: u32,
    pub metric: String,
    pub endpoint: Option<String>,
}

/// Which half of the identity moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebuildField {
    Model,
    Endpoint,
}

/// A required index rebuild, carrying both sides and the operator hint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebuildMismatch {
    pub field: RebuildField,
    pub existing: String,
    pub requested: String,
    pub rebuild_command: String,
}

impl std::fmt::Display for RebuildMismatch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.field {
            RebuildField::Model => write!(
                formatter,
                "Existing index uses a different embedding model (existing={} requested={}). Run \"{}\" to rebuild this index with the requested model.",
                self.existing, self.requested, self.rebuild_command
            ),
            RebuildField::Endpoint => write!(
                formatter,
                "Existing index uses a different embedding endpoint (existing={} requested={}). Run \"{}\" to rebuild this index with the requested endpoint.",
                self.existing, self.requested, self.rebuild_command
            ),
        }
    }
}

impl std::error::Error for RebuildMismatch {}

/// Assert a requested model can serve an existing index. `None` existing
/// (fresh index) always passes.
pub fn require_compatible_embedding(
    existing: Option<&EmbeddingIdentity>,
    requested: &EmbeddingIdentity,
    rebuild_command: &str,
) -> Result<(), RebuildMismatch> {
    let Some(existing) = existing else {
        return Ok(());
    };
    if existing.provider != requested.provider
        || existing.model != requested.model
        || existing.dimension != requested.dimension
        || existing.metric != requested.metric
    {
        return Err(RebuildMismatch {
            field: RebuildField::Model,
            existing: format!("{}/{}", existing.provider, existing.model),
            requested: format!("{}/{}", requested.provider, requested.model),
            rebuild_command: rebuild_command.to_string(),
        });
    }
    if existing.endpoint != requested.endpoint {
        return Err(RebuildMismatch {
            field: RebuildField::Endpoint,
            existing: existing
                .endpoint
                .clone()
                .unwrap_or_else(|| "(default)".to_string()),
            requested: requested
                .endpoint
                .clone()
                .unwrap_or_else(|| "(default)".to_string()),
            rebuild_command: rebuild_command.to_string(),
        });
    }
    Ok(())
}
