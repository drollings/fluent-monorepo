//! Artifact error taxonomy (extracted from `artifact.rs`).
//!
//! Single home for download/resolution failures so the downloader,
//! resolver, and callers share one `fallback_allowed` rule.

use std::fmt;

use crate::artifact::SourceKind;

/// Download failure taxonomy. Only `fallback_allowed` kinds try the next
/// mirror; anything else surfaces immediately.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    Http,
    Network,
    Timeout,
    Integrity,
    Filesystem,
    Aborted,
    Callback,
    InvalidInput,
}

/// A single-source download failure.
#[derive(Debug, Clone)]
pub struct ArtifactDownloadError {
    pub message: String,
    pub kind: FailureKind,
    pub source: Option<SourceKind>,
    pub artifact: Option<String>,
    pub status: Option<u16>,
}

impl ArtifactDownloadError {
    #[must_use]
    pub fn fallback_allowed(&self) -> bool {
        match self.kind {
            FailureKind::Network | FailureKind::Timeout | FailureKind::Integrity => true,
            FailureKind::Http => self.status.is_some_and(|status| {
                status == 403
                    || status == 404
                    || status == 408
                    || status == 429
                    || (500..=599).contains(&status)
            }),
            FailureKind::Filesystem
            | FailureKind::Aborted
            | FailureKind::Callback
            | FailureKind::InvalidInput => false,
        }
    }
}

impl fmt::Display for ArtifactDownloadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.message)
    }
}

impl std::error::Error for ArtifactDownloadError {}

/// Resolution outcome: either one source's failure, or both sources'
/// failures preserved together.
#[derive(Debug)]
pub enum ArtifactError {
    Download(ArtifactDownloadError),
    Resolution {
        model: String,
        primary: Box<ArtifactDownloadError>,
        fallback: Box<ArtifactDownloadError>,
    },
}

impl fmt::Display for ArtifactError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Download(error) => write!(formatter, "{error}"),
            Self::Resolution {
                model,
                primary,
                fallback,
            } => write!(
                formatter,
                "Unable to download artifacts for {model} from Hugging Face or ModelScope: {primary}; {fallback}"
            ),
        }
    }
}

impl std::error::Error for ArtifactError {}

#[cfg(test)]
#[path = "../tests/artifact_error.rs"]
mod tests;
