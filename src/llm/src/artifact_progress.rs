//! Model-level download progress aggregation for embedding callers.
//!
//! [`DownloadProgressReporter`] folds per-artifact byte reports into one
//! `downloading` event per report. Re-exported through [`super::artifact`]
//! so existing `fluent_llm::artifact::*` paths keep working.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use super::artifact::ModelArtifact;

// ---------------------------------------------------------------------------
// Aggregated progress reporter (one `downloading` event per report).
// ---------------------------------------------------------------------------

/// Model-level progress events surfaced to embedding callers.
#[derive(Debug, Clone, PartialEq, Eq)]
/// ---------------------------------------------------------------------------
/// Aggregated progress reporter (one `downloading` event per report).
/// ---------------------------------------------------------------------------
/// Model-level progress events surfaced to embedding callers.
pub enum EmbeddingProgress {
    Preparing {
        model: String,
    },
    Downloading {
        model: String,
        downloaded_bytes: u64,
        total_bytes: u64,
    },
    Ready {
        model: String,
    },
    Warning {
        model: String,
        message: String,
    },
}

/// Aggregates per-artifact byte reports into model-level progress events.
/// Shared-reference friendly: plan and progress updates take `&self` so
/// `Fn` download hooks can report without exclusive access.
///
/// `report` is O(1) per chunk: per-artifact bytes live in the map, while
/// running `downloaded` / `total` sums are cached in atomics. The mutex is
/// held only to update the single entry and adjust the cached downloaded
/// total; the completion callback fires after the lock is released.
pub struct DownloadProgressReporter<'a> {
    model: String,
    on_progress: Box<dyn Fn(EmbeddingProgress) + Send + Sync + 'a>,
    artifacts: std::sync::Mutex<HashMap<String, (u64, u64)>>,
    downloaded_total: AtomicU64,
    total_bytes: AtomicU64,
}

impl<'a> DownloadProgressReporter<'a> {
    pub fn new(model: &str, on_progress: impl Fn(EmbeddingProgress) + Send + Sync + 'a) -> Self {
        Self {
            model: model.to_string(),
            on_progress: Box::new(on_progress),
            artifacts: std::sync::Mutex::new(HashMap::new()),
            downloaded_total: AtomicU64::new(0),
            total_bytes: AtomicU64::new(0),
        }
    }

    pub fn start(&self) {
        (self.on_progress)(EmbeddingProgress::Preparing {
            model: self.model.clone(),
        });
    }

    pub fn set_download_plan(&self, artifacts: &[ModelArtifact]) {
        let Ok(mut plan) = self.artifacts.lock() else {
            return;
        };
        plan.clear();
        let mut total: u64 = 0;
        for artifact in artifacts {
            plan.insert(artifact.path.clone(), (0, artifact.size));
            total = total.saturating_add(artifact.size);
        }
        self.total_bytes.store(total, Ordering::Relaxed);
        self.downloaded_total.store(0, Ordering::Relaxed);
    }

    pub fn report(&self, artifact: &str, downloaded_bytes: u64) {
        let (downloaded, total) = {
            let Ok(mut plan) = self.artifacts.lock() else {
                return;
            };
            let Some(entry) = plan.get_mut(artifact) else {
                return;
            };
            // O(1): adjust only this entry, keep the cached sum in step.
            let old = entry.0;
            entry.0 = downloaded_bytes;
            if downloaded_bytes >= old {
                self.downloaded_total
                    .fetch_add(downloaded_bytes - old, Ordering::Relaxed);
            } else {
                self.downloaded_total
                    .fetch_sub(old - downloaded_bytes, Ordering::Relaxed);
            }
            (
                self.downloaded_total.load(Ordering::Relaxed),
                self.total_bytes.load(Ordering::Relaxed),
            )
        };
        (self.on_progress)(EmbeddingProgress::Downloading {
            model: self.model.clone(),
            downloaded_bytes: downloaded,
            total_bytes: total,
        });
    }

    /// Returns `false` when nobody listens (callers fall back to stderr).
    pub fn warning(&self, message: &str) -> bool {
        (self.on_progress)(EmbeddingProgress::Warning {
            model: self.model.clone(),
            message: message.to_string(),
        });
        true
    }

    pub fn finish(&self) {
        (self.on_progress)(EmbeddingProgress::Ready {
            model: self.model.clone(),
        });
    }
}
