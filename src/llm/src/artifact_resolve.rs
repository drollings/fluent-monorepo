//! Pure resolution side of the pinned model-artifact plane.
//!
//! Option normalization, source/artifact validation, manifest construction,
//! snapshot fingerprinting, cache validation (completion markers plus content
//! hashes), and marker writes. Downloads, file identity, and local-path
//! containment live in [`super::artifact_download`]; user-facing progress
//! aggregation lives in [`super::artifact_progress`]. The [`super::artifact`]
//! facade owns the public types and re-exports this module's public surface.

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use crate::artifact_lock::LockOptions;

use super::artifact::{
    ArtifactFetcher, ArtifactProgressHook, DownloadPlanHook, FallbackHook, ModelArtifact,
    ModelArtifactSource, ResolveArtifactsOptions, SourceKind,
};
use super::artifact_download::{is_missing, safe_local_path};
use crate::artifact_error::{ArtifactDownloadError, ArtifactError, FailureKind};

/// Completion-marker schema version.
///
/// Version 2 replaced the millisecond `mtimeMs`/`ctimeMs` stamps with
/// nanosecond ones and added `stampResolved`. A version-1 marker predates the
/// resolution fix, so it is treated as no marker at all: the cache falls back
/// to full hash verification once and a version-2 marker is written in its
/// place. Paying one verification pass on upgrade is the cheap direction — the
/// alternative is trusting stamps known to be too coarse to detect a change.
const MANIFEST_VERSION: u32 = 2;

pub(crate) struct NormalizedOptions<'a> {
    pub(crate) model: String,
    pub(crate) sources: Vec<ModelArtifactSource>,
    pub(crate) artifacts: Vec<ModelArtifact>,
    pub(crate) on_progress: Option<ArtifactProgressHook<'a>>,
    pub(crate) on_download_plan: Option<DownloadPlanHook<'a>>,
    pub(crate) on_fallback: Option<FallbackHook<'a>>,
    pub(crate) fetcher: &'a dyn ArtifactFetcher,
    pub(crate) response_header_ms: u64,
    pub(crate) read_idle_ms: u64,
    pub(crate) lock: LockOptions,
}

// ---------------------------------------------------------------------------
// Validation (before any filesystem or network access).
// ---------------------------------------------------------------------------

/// ---------------------------------------------------------------------------
/// Validation (before any filesystem or network access).
/// ---------------------------------------------------------------------------
pub(crate) fn normalize_options<'a>(
    options: &ResolveArtifactsOptions<'a>,
) -> Result<NormalizedOptions<'a>, ArtifactError> {
    if options.model.trim().is_empty() {
        return Err(invalid_input("Model reference must not be empty"));
    }
    if options.artifacts.is_empty() {
        return Err(invalid_input(format!(
            "At least one artifact is required for {}",
            options.model
        )));
    }
    let mut kinds = std::collections::HashSet::new();
    for source in &options.sources {
        if !kinds.insert(source.kind) {
            return Err(invalid_input(format!(
                "Duplicate artifact source '{source}'",
                source = source.kind
            )));
        }
        validate_source(source)?;
    }
    if kinds.is_empty() {
        return Err(invalid_input(format!(
            "At least one artifact source is required for {}",
            options.model
        )));
    }
    let mut paths = std::collections::HashSet::new();
    for artifact in &options.artifacts {
        validate_relative_path(&artifact.path, "artifact path")?;
        if !paths.insert(artifact.path.clone()) {
            return Err(invalid_input(format!(
                "Duplicate artifact path '{}'",
                artifact.path
            )));
        }
        if artifact.size > i64::MAX as u64 {
            return Err(invalid_input(format!(
                "Invalid size for artifact '{}'",
                artifact.path
            )));
        }
        if !is_sha256_hex(&artifact.sha256) {
            return Err(invalid_input(format!(
                "Invalid SHA-256 for artifact '{}'",
                artifact.path
            )));
        }
    }
    for source in &options.sources {
        for key in source.local_paths.keys() {
            if !paths.contains(key) {
                return Err(invalid_input(format!(
                    "{} local path mapping references unknown artifact '{key}'",
                    source.kind
                )));
            }
        }
    }
    let timeouts = options.timeouts;
    for (name, value) in [
        ("responseHeaderMs", timeouts.response_header_ms),
        ("readIdleMs", timeouts.read_idle_ms),
        ("lockPollMs", options.lock.poll_ms),
        ("lockStaleMs", options.lock.stale_ms),
        ("lockHeartbeatMs", options.lock.heartbeat_ms),
    ] {
        if value == 0 {
            return Err(invalid_input(format!("{name} must be a positive number")));
        }
    }
    if options.lock.heartbeat_ms >= options.lock.stale_ms {
        return Err(invalid_input(
            "lock heartbeat must be shorter than its stale timeout",
        ));
    }
    let mut sources = options.sources.clone();
    sources.sort_by_key(|source| match source.kind {
        SourceKind::HuggingFace => 0,
        SourceKind::ModelScope => 1,
    });
    Ok(NormalizedOptions {
        model: options.model.to_string(),
        sources,
        artifacts: options
            .artifacts
            .iter()
            .map(|artifact| ModelArtifact {
                sha256: artifact.sha256.to_lowercase(),
                ..artifact.clone()
            })
            .collect(),
        on_progress: options.on_progress,
        on_download_plan: options.on_download_plan,
        on_fallback: options.on_fallback,
        fetcher: options.fetcher,
        response_header_ms: timeouts.response_header_ms,
        read_idle_ms: timeouts.read_idle_ms,
        lock: options.lock,
    })
}

fn validate_source(source: &ModelArtifactSource) -> Result<(), ArtifactError> {
    if source.repo.trim().is_empty() || source.revision.trim().is_empty() {
        return Err(invalid_input(format!(
            "{} repo and revision must not be empty",
            source.kind
        )));
    }
    validate_relative_path(&source.repo, "repository")?;
    if source.revision.contains('\0') || source.revision == "." || source.revision == ".." {
        return Err(invalid_input(format!("Invalid {} revision", source.kind)));
    }
    if source.cache_directory.to_string_lossy().trim().is_empty()
        || source.cache_directory.to_string_lossy().contains('\0')
    {
        return Err(invalid_input(format!(
            "{} cache directory must not be empty",
            source.kind
        )));
    }
    let mut local_paths = std::collections::HashSet::new();
    for (artifact, local) in &source.local_paths {
        validate_relative_path(artifact, "artifact mapping key")?;
        validate_relative_path(local, "local artifact path")?;
        if !local_paths.insert(local.clone()) {
            return Err(invalid_input(format!(
                "Multiple {} artifacts map to '{local}'",
                source.kind
            )));
        }
    }
    Ok(())
}

fn validate_relative_path(path: &str, label: &str) -> Result<(), ArtifactError> {
    let normalized = path.replace('\\', "/");
    let bad = normalized.is_empty()
        || normalized.contains('\0')
        || Path::new(path).is_absolute()
        || normalized.starts_with('/')
        || normalized
            .split('/')
            .any(|segment| segment.is_empty() || segment == "." || segment == "..");
    if bad {
        return Err(invalid_input(format!("Invalid {label} '{path}'")));
    }
    Ok(())
}
#[must_use]
fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}
#[must_use]
pub(crate) fn invalid_input(message: impl Into<String>) -> ArtifactError {
    ArtifactError::Download(ArtifactDownloadError {
        message: message.into(),
        kind: FailureKind::InvalidInput,
        source: None,
        artifact: None,
        status: None,
    })
}

// ---------------------------------------------------------------------------
// Manifests, markers, fingerprints.
// ---------------------------------------------------------------------------

/// ---------------------------------------------------------------------------
/// Manifests, markers, fingerprints.
/// ---------------------------------------------------------------------------
pub(crate) struct SourceManifest {
    pub(crate) fingerprint: String,
    pub(crate) marker_path: PathBuf,
    pub(crate) lock_path: PathBuf,
    pub(crate) local_paths: HashMap<String, String>,
}

pub(crate) fn create_source_manifest(
    model: &str,
    source: &ModelArtifactSource,
    artifacts: &[ModelArtifact],
) -> Result<SourceManifest, ArtifactError> {
    let mut local_paths = HashMap::new();
    let mut seen = std::collections::HashSet::new();
    for artifact in artifacts {
        let local = source
            .local_paths
            .get(&artifact.path)
            .cloned()
            .unwrap_or_else(|| artifact.path.clone());
        validate_relative_path(&local, "local artifact path")?;
        if !seen.insert(local.clone()) {
            return Err(invalid_input(format!(
                "Multiple {} artifacts map to '{local}'",
                source.kind
            )));
        }
        local_paths.insert(artifact.path.clone(), local);
    }
    let fingerprint = snapshot_fingerprint(model, source, artifacts);
    Ok(SourceManifest {
        fingerprint: fingerprint.clone(),
        marker_path: snapshot_marker_path(source, &fingerprint),
        lock_path: snapshot_lock_path(source, &fingerprint),
        local_paths,
    })
}

/// Fingerprint identifying one model snapshot recipe. Changing any pin
/// (repo, revision, artifact bytes, layout) changes the fingerprint, so
/// stale caches never validate against a new recipe.
#[must_use]
pub fn snapshot_fingerprint(
    model: &str,
    source: &ModelArtifactSource,
    artifacts: &[ModelArtifact],
) -> String {
    let mut local_paths: Vec<(&str, &str)> = Vec::with_capacity(artifacts.len());
    for artifact in artifacts {
        let local = source
            .local_paths
            .get(&artifact.path)
            .map_or(artifact.path.as_str(), String::as_str);
        local_paths.push((artifact.path.as_str(), local));
    }
    let serialized = serde_json::json!({
        "version": MANIFEST_VERSION,
        "model": model,
        "source": {
            "kind": source.kind.to_string(),
            "repo": source.repo,
            "revision": source.revision,
        },
        "artifacts": artifacts.iter().zip(local_paths.iter()).map(|(artifact, (path, local))| {
            serde_json::json!({
                "path": path,
                "localPath": local,
                "size": artifact.size,
                "sha256": artifact.sha256.to_lowercase(),
            })
        }).collect::<Vec<_>>(),
    });
    let digest = common_core::hash::sha256_hex(serialized.to_string().as_bytes());
    digest[..24].to_string()
}

/// Marker filename prefix for one snapshot recipe. The legacy
/// `.guidance-artifacts-` prefix is still accepted on read so caches
/// validated before the rename keep validating without a rehash.
const MARKER_PREFIX: &str = ".fluent-llm-artifacts-";
const LEGACY_MARKER_PREFIX: &str = ".guidance-artifacts-";

/// Completion-marker path for one snapshot recipe.
#[must_use]
pub fn snapshot_marker_path(source: &ModelArtifactSource, fingerprint: &str) -> PathBuf {
    source
        .cache_directory
        .join(format!("{MARKER_PREFIX}{fingerprint}.complete"))
}

/// Legacy completion-marker path, accepted on read for caches validated
/// before the rename.
#[must_use]
pub(crate) fn legacy_snapshot_marker_path(
    source: &ModelArtifactSource,
    fingerprint: &str,
) -> PathBuf {
    source
        .cache_directory
        .join(format!("{LEGACY_MARKER_PREFIX}{fingerprint}.complete"))
}

/// Lock path serializing writers of one snapshot recipe.
#[must_use]
pub fn snapshot_lock_path(source: &ModelArtifactSource, fingerprint: &str) -> PathBuf {
    source
        .cache_directory
        .join(format!("{MARKER_PREFIX}{fingerprint}.lock"))
}

// ---------------------------------------------------------------------------
// Cache validation.
// ---------------------------------------------------------------------------

/// ---------------------------------------------------------------------------
/// Cache validation.
/// ---------------------------------------------------------------------------
pub(crate) fn validate_snapshot(
    model: &str,
    source: &ModelArtifactSource,
    artifacts: &[ModelArtifact],
    manifest: &SourceManifest,
) -> Result<bool, ArtifactError> {
    if has_valid_complete_marker(model, source, artifacts, manifest)? {
        return Ok(true);
    }
    for artifact in artifacts {
        if !validate_artifact(model, source, artifact, manifest)? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn has_valid_complete_marker(
    model: &str,
    source: &ModelArtifactSource,
    artifacts: &[ModelArtifact],
    manifest: &SourceManifest,
) -> Result<bool, ArtifactError> {
    // Prefer the generic marker; fall back to the legacy `.guidance` marker
    // so caches validated before the rename keep validating without rehash.
    let marker_path = if manifest.marker_path.exists() {
        manifest.marker_path.clone()
    } else {
        legacy_snapshot_marker_path(source, &manifest.fingerprint)
    };
    let text = match std::fs::read_to_string(&marker_path) {
        Ok(text) => text,
        Err(error) if is_missing(&error) => return Ok(false),
        Err(error) => {
            return Err(filesystem_error(
                format!(
                    "Unable to inspect {} artifact completion marker",
                    source.kind
                ),
                source,
                None,
                error,
            )
            .into());
        }
    };
    let marker: serde_json::Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(_) => return Ok(false),
    };
    if marker.get("version").and_then(serde_json::Value::as_u64)
        != Some(u64::from(MANIFEST_VERSION))
        || marker
            .get("fingerprint")
            .and_then(serde_json::Value::as_str)
            != Some(&manifest.fingerprint)
        || !marker
            .get("files")
            .is_some_and(serde_json::Value::is_object)
    {
        return Ok(false);
    }
    let files = &marker["files"];
    for artifact in artifacts {
        let recorded = &files[&artifact.path];
        if !recorded.is_object() {
            return Ok(false);
        }
        let local = safe_local_path(
            &source.cache_directory,
            &manifest.local_paths[&artifact.path],
        )?;
        let stats = match std::fs::metadata(&local) {
            Ok(stats) => stats,
            Err(error) if is_missing(&error) => return Ok(false),
            Err(error) => {
                return Err(filesystem_error(
                    format!(
                        "Unable to inspect {} artifact completion marker",
                        source.kind
                    ),
                    source,
                    None,
                    error,
                )
                .into());
            }
        };
        // Size is a hard gate under any timestamp resolution: a differing
        // length is a change, and reading it costs nothing.
        if !stats.is_file()
            || stats.len() != artifact.size
            || stats.len() != recorded["size"].as_u64().unwrap_or(u64::MAX)
        {
            return Ok(false);
        }
        let stamp = MarkerStamp::of(&stats);
        if stamp.resolved && recorded["stampResolved"].as_bool().unwrap_or(false) {
            // Fast path: the marker was written against, and the filesystem
            // still reports, a sub-millisecond remainder. Equal stamps then
            // mean the bytes are the bytes we pinned.
            if !stamp.matches(recorded) {
                return Ok(false);
            }
        } else if !content_matches_spec_hash(model, source, artifact, &local)? {
            // The stamp cannot carry the decision — either the filesystem is
            // not reporting usable resolution, or the recorded stamp did not.
            // Hash against the spec instead of concluding "unchanged" from a
            // timestamp that may never have moved.
            return Ok(false);
        }
    }
    Ok(true)
}

/// The change signal recorded for one cached artifact.
///
/// Nanosecond resolution is load-bearing. A millisecond stamp cannot tell a
/// same-size in-place rewrite from no rewrite at all, so an artifact mutated
/// inside the same millisecond as the recorded stamp still matched its marker
/// and the cache trusted mutated bytes. `resolved` records whether the
/// filesystem actually reported a sub-millisecond remainder for this file; a
/// stamp that did not is not evidence of change *or* of its absence, so
/// validation falls back to the pinned content hash.
#[derive(Debug, Clone, Copy)]
struct MarkerStamp {
    mtime_ns: u64,
    ctime_ns: u64,
    resolved: bool,
}

impl MarkerStamp {
    #[must_use]
    fn of(stats: &std::fs::Metadata) -> Self {
        let mtime_ns = common_core::io::mtime_ns(stats);
        let ctime_ns = common_core::io::ctime_ns(stats);
        Self {
            mtime_ns,
            ctime_ns,
            // ctime is the second witness: some filesystems leave mtime
            // whole-second while ctime keeps a remainder, and vice versa.
            resolved: common_core::io::timestamp_is_resolved(mtime_ns)
                || common_core::io::timestamp_is_resolved(ctime_ns),
        }
    }
    #[must_use]
    fn matches(&self, recorded: &serde_json::Value) -> bool {
        self.mtime_ns == recorded["mtimeNs"].as_u64().unwrap_or(u64::MAX)
            && self.ctime_ns == recorded["ctimeNs"].as_u64().unwrap_or(u64::MAX)
    }
}

/// Compare a cached file's bytes against the artifact's pinned spec hash.
pub(crate) fn content_matches_spec_hash(
    model: &str,
    source: &ModelArtifactSource,
    artifact: &ModelArtifact,
    local: &Path,
) -> Result<bool, ArtifactError> {
    let digest = common_core::hash::hash_file(local, common_core::hash::HashAlgorithm::Sha256)
        .map_err(|error| {
            filesystem_error(
                format!(
                    "Unable to validate cached artifact '{}' for {model}",
                    artifact.path
                ),
                source,
                Some(&artifact.path),
                error,
            )
        })?;
    Ok(digest == artifact.sha256.to_lowercase())
}

pub(crate) fn validate_artifact(
    model: &str,
    source: &ModelArtifactSource,
    artifact: &ModelArtifact,
    manifest: &SourceManifest,
) -> Result<bool, ArtifactError> {
    let local = safe_local_path(
        &source.cache_directory,
        &manifest.local_paths[&artifact.path],
    )?;
    let stats = match std::fs::metadata(&local) {
        Ok(stats) => stats,
        Err(error) if is_missing(&error) => return Ok(false),
        Err(error) => {
            return Err(filesystem_error(
                format!(
                    "Unable to validate cached artifact '{}' for {model}",
                    artifact.path
                ),
                source,
                Some(&artifact.path),
                error,
            )
            .into());
        }
    };
    if !stats.is_file() || stats.len() != artifact.size {
        return Ok(false);
    }
    content_matches_spec_hash(model, source, artifact, &local)
}

// ---------------------------------------------------------------------------
// Completion markers.
// ---------------------------------------------------------------------------

/// ---------------------------------------------------------------------------
/// Completion markers.
/// ---------------------------------------------------------------------------
pub(crate) fn write_complete_marker(
    source: &ModelArtifactSource,
    manifest: &SourceManifest,
) -> Result<(), ArtifactError> {
    let mut files = serde_json::Map::new();
    for (artifact_path, local_path) in &manifest.local_paths {
        let local = safe_local_path(&source.cache_directory, local_path)?;
        let stats = std::fs::metadata(&local).map_err(|error| {
            filesystem_error(
                format!("Unable to record completed {} model snapshot", source.kind),
                source,
                None,
                error,
            )
        })?;
        if !stats.is_file() {
            return Err(ArtifactError::from(filesystem_error(
                format!("Unable to record completed {} model snapshot", source.kind),
                source,
                None,
                io::Error::other(format!("Artifact '{artifact_path}' is not a file")),
            )));
        }
        let stamp = MarkerStamp::of(&stats);
        files.insert(
            artifact_path.clone(),
            serde_json::json!({
                "size": stats.len(),
                "mtimeNs": stamp.mtime_ns,
                "ctimeNs": stamp.ctime_ns,
                "stampResolved": stamp.resolved,
            }),
        );
    }
    let marker = serde_json::json!({
        "version": MANIFEST_VERSION,
        "fingerprint": manifest.fingerprint,
        "files": files,
    });
    let text = serde_json::to_string(&marker).map_err(|error| {
        filesystem_error(
            format!("Unable to record completed {} model snapshot", source.kind),
            source,
            None,
            error,
        )
    })?;
    common_core::io::write_atomic(&manifest.marker_path, text.as_bytes()).map_err(|error| {
        ArtifactError::from(filesystem_error(
            format!("Unable to record completed {} model snapshot", source.kind),
            source,
            None,
            error,
        ))
    })
}

pub(crate) fn write_complete_marker_best_effort(
    model: &str,
    source: &ModelArtifactSource,
    artifacts: &[ModelArtifact],
    manifest: &SourceManifest,
) {
    // The marker is only a hashing optimization: a valid read-only cache
    // stays usable even when metadata cannot be written beside it.
    let complete = has_valid_complete_marker(model, source, artifacts, manifest);
    if !complete.unwrap_or(false) {
        let _ = write_complete_marker(source, manifest);
    }
}
#[must_use]
pub(crate) fn filesystem_error(
    message: impl Into<String>,
    source: &ModelArtifactSource,
    artifact: Option<&str>,
    cause: impl fmt::Debug,
) -> ArtifactDownloadError {
    ArtifactDownloadError {
        message: format!("{}: {cause:?}", message.into()),
        kind: FailureKind::Filesystem,
        source: Some(source.kind),
        artifact: artifact.map(str::to_string),
        status: None,
    }
}
