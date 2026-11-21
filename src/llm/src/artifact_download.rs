//! Download side of the pinned model-artifact plane.
//!
//! Snapshot fetching with per-chunk deadlines, hash-capped streaming into
//! unique `.part-*` files, atomic install (Windows replace path included),
//! lock-heartbeat pacing, file-identity guards, and cache-contained local
//! paths. Pure validation and marker logic live in
//! [`super::artifact_resolve`]; the [`super::artifact`] facade owns the
//! public types and calls [`download_source_snapshot`].

use std::io;
use std::path::{Component, Path, PathBuf};

use super::artifact::{
    invoke_download_plan_callback, invoke_progress_callback, model_artifact_url, ArtifactBody,
    ArtifactDownloadError, ArtifactFetchError, ArtifactFetchResponse, ModelArtifact,
    ModelArtifactSource,
};
use super::artifact_resolve::{
    filesystem_error, has_valid_complete_marker, invalid_input, validate_artifact,
    write_complete_marker, NormalizedOptions, SourceManifest,
};
use crate::artifact_error::{ArtifactError, FailureKind};
use crate::artifact_lock::{acquire_artifact_cache_lock, LockError};

// ---------------------------------------------------------------------------
// Download.
// ---------------------------------------------------------------------------

/// ---------------------------------------------------------------------------
/// Download.
/// ---------------------------------------------------------------------------
pub(crate) async fn download_source_snapshot(
    options: &NormalizedOptions<'_>,
    source: &ModelArtifactSource,
    manifest: &SourceManifest,
) -> Result<(), ArtifactDownloadError> {
    if let Err(error) = std::fs::create_dir_all(&source.cache_directory) {
        return Err(filesystem_error(
            format!("Unable to prepare {} model cache", source.kind),
            source,
            None,
            error,
        ));
    }
    let mut lock = acquire_artifact_cache_lock(&manifest.lock_path, &options.lock)
        .await
        .map_err(|error| match error {
            LockError::Io(error) => filesystem_error(
                format!("Unable to prepare {} model cache", source.kind),
                source,
                None,
                error,
            ),
            LockError::NotOwned => filesystem_error(
                format!("Unable to prepare {} model cache", source.kind),
                source,
                None,
                io::Error::other("snapshot lock lost"),
            ),
        })?;
    // Another writer may have completed the snapshot while we waited.
    if has_valid_complete_marker(&options.model, source, &options.artifacts, manifest)
        .map_err(flatten_artifact_error)?
    {
        lock.release().ok();
        return Ok(());
    }
    let mut missing = Vec::new();
    for artifact in &options.artifacts {
        if !validate_artifact(&options.model, source, artifact, manifest)
            .map_err(flatten_artifact_error)?
        {
            missing.push(artifact.clone());
        }
    }
    invoke_download_plan_callback(options, &missing)?;
    let result = download_missing(options, source, manifest, &missing, &mut lock).await;
    lock.release().ok();
    result?;
    write_complete_marker(source, manifest).map_err(flatten_artifact_error)?;
    Ok(())
}

async fn download_missing(
    options: &NormalizedOptions<'_>,
    source: &ModelArtifactSource,
    manifest: &SourceManifest,
    missing: &[ModelArtifact],
    lock: &mut crate::artifact_lock::ArtifactCacheLock,
) -> Result<(), ArtifactDownloadError> {
    for artifact in missing {
        download_artifact(options, source, artifact, manifest, lock).await?;
    }
    lock.assert_owned().map_err(|error| match error {
        LockError::Io(error) => filesystem_error(
            format!("Unable to prepare {} model cache", source.kind),
            source,
            None,
            error,
        ),
        LockError::NotOwned => filesystem_error(
            format!("Unable to prepare {} model cache", source.kind),
            source,
            None,
            io::Error::other("snapshot lock lost"),
        ),
    })
}
#[must_use]
fn flatten_artifact_error(error: ArtifactError) -> ArtifactDownloadError {
    match error {
        ArtifactError::Download(download) => download,
        ArtifactError::Resolution { fallback, .. } => *fallback,
    }
}

async fn download_artifact(
    options: &NormalizedOptions<'_>,
    source: &ModelArtifactSource,
    artifact: &ModelArtifact,
    manifest: &SourceManifest,
    lock: &mut crate::artifact_lock::ArtifactCacheLock,
) -> Result<(), ArtifactDownloadError> {
    let destination = safe_local_path(
        &source.cache_directory,
        &manifest.local_paths[&artifact.path],
    )
    .map_err(flatten_artifact_error)?;
    let partial = partial_path(&destination);
    let url = model_artifact_url(source, &artifact.path);
    let result = download_artifact_inner(
        options,
        source,
        artifact,
        manifest,
        &destination,
        &partial,
        &url,
        lock,
    )
    .await;
    // Partial files never leak beside the destination.
    let _ = std::fs::remove_file(&partial);
    result
}

#[allow(clippy::too_many_arguments)]
async fn download_artifact_inner(
    options: &NormalizedOptions<'_>,
    source: &ModelArtifactSource,
    artifact: &ModelArtifact,
    manifest: &SourceManifest,
    destination: &Path,
    partial: &Path,
    url: &str,
    lock: &mut crate::artifact_lock::ArtifactCacheLock,
) -> Result<(), ArtifactDownloadError> {
    if let Some(parent) = destination.parent() {
        if let Err(error) = std::fs::create_dir_all(parent) {
            return Err(filesystem_error(
                format!("Unable to prepare local artifact '{}'", artifact.path),
                source,
                Some(&artifact.path),
                error,
            ));
        }
    }
    let original = inspect_file_identity(destination).map_err(|error| {
        filesystem_error(
            format!("Unable to prepare local artifact '{}'", artifact.path),
            source,
            Some(&artifact.path),
            error,
        )
    })?;
    {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(partial)
            .map(|_| ())
            .map_err(|error| {
                filesystem_error(
                    format!("Unable to prepare local artifact '{}'", artifact.path),
                    source,
                    Some(&artifact.path),
                    error,
                )
            })?;
    }

    invoke_progress_callback(options, source, artifact, 0)?;
    let mut response = with_header_deadline(options, source, artifact, url).await?;

    if !(200..300).contains(&response.status) {
        return Err(ArtifactDownloadError {
            message: format!(
                "HTTP {} {} while downloading model from {}",
                response.status, response.status_text, source.kind
            ),
            kind: FailureKind::Http,
            source: Some(source.kind),
            artifact: Some(artifact.path.clone()),
            status: Some(response.status),
        });
    }

    use sha2::Digest as _;
    let mut hasher = sha2::Sha256::new();
    let mut downloaded: u64 = 0;
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(partial)
        .map_err(|error| {
            filesystem_error(
                format!("Unable to write local artifact '{}'", artifact.path),
                source,
                Some(&artifact.path),
                error,
            )
        })?;
    loop {
        let chunk =
            with_read_idle_deadline(options, source, artifact, response.body.as_mut()).await?;
        let Some(bytes) = chunk else { break };
        {
            use io::Write as _;
            if let Err(error) = file.write_all(&bytes) {
                return Err(filesystem_error(
                    format!("Unable to write local artifact '{}'", artifact.path),
                    source,
                    Some(&artifact.path),
                    error,
                ));
            }
        }
        hasher.update(&bytes);
        downloaded += bytes.len() as u64;
        if downloaded > artifact.size {
            return Err(ArtifactDownloadError {
                message: format!(
                    "Integrity check failed for '{}' from {}: response exceeded the expected {} bytes",
                    artifact.path, source.kind, artifact.size
                ),
                kind: FailureKind::Integrity,
                source: Some(source.kind),
                artifact: Some(artifact.path.clone()),
                status: None,
            });
        }
        lock.touch().map_err(|error| match error {
            LockError::Io(error) => filesystem_error(
                format!("Unable to write local artifact '{}'", artifact.path),
                source,
                Some(&artifact.path),
                error,
            ),
            LockError::NotOwned => filesystem_error(
                format!("Unable to write local artifact '{}'", artifact.path),
                source,
                Some(&artifact.path),
                io::Error::other("snapshot lock lost"),
            ),
        })?;
        invoke_progress_callback(options, source, artifact, downloaded)?;
    }
    if let Err(error) = file.sync_all() {
        return Err(filesystem_error(
            format!("Unable to finish local artifact '{}'", artifact.path),
            source,
            Some(&artifact.path),
            error,
        ));
    }
    drop(file);

    let actual = common_core::hash::hex_encode(&hasher.finalize());
    if downloaded != artifact.size || actual != artifact.sha256.to_lowercase() {
        return Err(ArtifactDownloadError {
            message: format!(
                "Integrity check failed for '{}' from {}: expected {} bytes/{}, received {downloaded} bytes/{actual}",
                artifact.path,
                source.kind,
                artifact.size,
                artifact.sha256.to_lowercase()
            ),
            kind: FailureKind::Integrity,
            source: Some(source.kind),
            artifact: Some(artifact.path.clone()),
            status: None,
        });
    }

    install_downloaded_artifact(
        &options.model,
        source,
        artifact,
        manifest,
        destination,
        partial,
        original,
        lock,
    )
    .await
}

async fn with_header_deadline(
    options: &NormalizedOptions<'_>,
    source: &ModelArtifactSource,
    artifact: &ModelArtifact,
    url: &str,
) -> Result<ArtifactFetchResponse, ArtifactDownloadError> {
    let fetch = options.fetcher.fetch(url);
    match tokio::time::timeout(
        std::time::Duration::from_millis(options.response_header_ms),
        fetch,
    )
    .await
    {
        Ok(Ok(response)) => Ok(response),
        Ok(Err(ArtifactFetchError::Network(message))) => Err(ArtifactDownloadError {
            message: format!(
                "Unable to request model artifact from {}: {message}",
                source.kind
            ),
            kind: FailureKind::Network,
            source: Some(source.kind),
            artifact: Some(artifact.path.clone()),
            status: None,
        }),
        Ok(Err(ArtifactFetchError::Cancelled)) => Err(ArtifactDownloadError {
            message: format!(
                "Unable to request model artifact from {}: request was aborted",
                source.kind
            ),
            kind: FailureKind::Aborted,
            source: Some(source.kind),
            artifact: Some(artifact.path.clone()),
            status: None,
        }),
        Err(_) => Err(ArtifactDownloadError {
            message: format!(
                "Unable to request model artifact from {}: Timed out waiting for response headers",
                source.kind
            ),
            kind: FailureKind::Timeout,
            source: Some(source.kind),
            artifact: Some(artifact.path.clone()),
            status: None,
        }),
    }
}

async fn with_read_idle_deadline(
    options: &NormalizedOptions<'_>,
    source: &ModelArtifactSource,
    artifact: &ModelArtifact,
    body: &mut dyn ArtifactBody,
) -> Result<Option<Vec<u8>>, ArtifactDownloadError> {
    loop {
        match tokio::time::timeout(
            std::time::Duration::from_millis(options.read_idle_ms),
            body.next_chunk(),
        )
        .await
        {
            // Empty chunks carry no data; keep waiting inside the idle budget.
            Ok(Some(Ok(bytes))) if bytes.is_empty() => {}
            Ok(Some(Ok(bytes))) => return Ok(Some(bytes)),
            Ok(Some(Err(ArtifactFetchError::Network(message)))) => {
                return Err(ArtifactDownloadError {
                    message: format!(
                        "Model download stream failed from {}: {message}",
                        source.kind
                    ),
                    kind: FailureKind::Network,
                    source: Some(source.kind),
                    artifact: Some(artifact.path.clone()),
                    status: None,
                });
            }
            Ok(Some(Err(ArtifactFetchError::Cancelled))) => {
                return Err(ArtifactDownloadError {
                    message: format!(
                        "Model download stream failed from {}: request was aborted",
                        source.kind
                    ),
                    kind: FailureKind::Aborted,
                    source: Some(source.kind),
                    artifact: Some(artifact.path.clone()),
                    status: None,
                });
            }
            Ok(None) => return Ok(None),
            Err(_) => {
                return Err(ArtifactDownloadError {
                    message: format!(
                        "Model download stream failed from {}: Timed out waiting for network read",
                        source.kind
                    ),
                    kind: FailureKind::Timeout,
                    source: Some(source.kind),
                    artifact: Some(artifact.path.clone()),
                    status: None,
                });
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
// The only await inside is `cfg(windows)`-gated (`replace_on_windows`); on
// other platforms clippy correctly sees no await, hence the allow.
#[allow(clippy::unused_async)]
/// The only await inside is `cfg(windows)`-gated (`replace_on_windows`); on
/// other platforms clippy correctly sees no await, hence the allow.
async fn install_downloaded_artifact(
    model: &str,
    source: &ModelArtifactSource,
    artifact: &ModelArtifact,
    manifest: &SourceManifest,
    destination: &Path,
    partial: &Path,
    original: Option<FileIdentity>,
    lock: &mut crate::artifact_lock::ArtifactCacheLock,
) -> Result<(), ArtifactDownloadError> {
    assert_lock_owned(source, artifact, lock)?;
    let current = inspect_file_identity(destination).map_err(|error| {
        filesystem_error(
            format!("Unable to install local artifact '{}'", artifact.path),
            source,
            Some(&artifact.path),
            error,
        )
    })?;
    if !same_file_identity(original.as_ref(), current.as_ref()) {
        if validate_artifact(model, source, artifact, manifest).map_err(flatten_artifact_error)? {
            return Ok(());
        }
        return Err(filesystem_error(
            format!("Unable to install local artifact '{}'", artifact.path),
            source,
            Some(&artifact.path),
            io::Error::other("Artifact destination changed concurrently while downloading"),
        ));
    }
    if current
        .as_ref()
        .is_some_and(|identity| !identity.replaceable)
    {
        return Err(filesystem_error(
            format!("Unable to install local artifact '{}'", artifact.path),
            source,
            Some(&artifact.path),
            io::Error::other(format!(
                "Refusing to replace non-file destination '{}'",
                destination.display()
            )),
        ));
    }
    match std::fs::rename(partial, destination) {
        Ok(()) => Ok(()),
        #[cfg(windows)]
        Err(error) if is_windows_replace_error(&error) => {
            replace_on_windows(
                destination,
                partial,
                &current,
                lock,
                model,
                source,
                artifact,
            )
            .await
        }
        Err(error) => Err(filesystem_error(
            format!("Unable to install local artifact '{}'", artifact.path),
            source,
            Some(&artifact.path),
            error,
        )),
    }
}

fn assert_lock_owned(
    source: &ModelArtifactSource,
    artifact: &ModelArtifact,
    lock: &mut crate::artifact_lock::ArtifactCacheLock,
) -> Result<(), ArtifactDownloadError> {
    lock.assert_owned().map_err(|error| match error {
        LockError::Io(error) => filesystem_error(
            format!("Unable to install local artifact '{}'", artifact.path),
            source,
            Some(&artifact.path),
            error,
        ),
        LockError::NotOwned => filesystem_error(
            format!("Unable to install local artifact '{}'", artifact.path),
            source,
            Some(&artifact.path),
            io::Error::other("snapshot lock lost"),
        ),
    })
}

#[cfg(windows)]
fn is_windows_replace_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::AlreadyExists
    )
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
async fn replace_on_windows(
    destination: &Path,
    partial: &Path,
    expected: &Option<FileIdentity>,
    lock: &mut crate::artifact_lock::ArtifactCacheLock,
    model: &str,
    source: &ModelArtifactSource,
    artifact: &ModelArtifact,
) -> Result<(), ArtifactDownloadError> {
    assert_lock_owned(source, artifact, lock)?;
    let current = inspect_file_identity(destination).map_err(|error| {
        filesystem_error(
            format!("Unable to install local artifact '{}'", artifact.path),
            source,
            Some(&artifact.path),
            error,
        )
    })?;
    if !same_file_identity(expected.as_ref(), current.as_ref()) {
        return Err(filesystem_error(
            format!("Unable to install local artifact '{}'", artifact.path),
            source,
            Some(&artifact.path),
            io::Error::other("Artifact destination changed concurrently while replacing"),
        ));
    }
    let displaced = destination.with_file_name(format!(
        "{}..replaced-{}-{}",
        destination
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        std::process::id(),
        now_ms()
    ));
    if let Err(error) = std::fs::rename(destination, &displaced) {
        return Err(filesystem_error(
            format!("Unable to install local artifact '{}'", artifact.path),
            source,
            Some(&artifact.path),
            error,
        ));
    }
    assert_lock_owned(source, artifact, lock)?;
    let installed = std::fs::rename(partial, destination);
    match installed {
        Ok(()) => {
            let _ = std::fs::remove_file(&displaced);
            Ok(())
        }
        Err(error) => {
            let recreated = inspect_file_identity(destination)
                .map(|identity| identity.is_some())
                .unwrap_or(true);
            if !recreated {
                let _ = std::fs::rename(&displaced, destination);
            }
            Err(filesystem_error(
                format!("Unable to install local artifact '{}'", artifact.path),
                source,
                Some(&artifact.path),
                error,
            ))
        }
    }
}

// ---------------------------------------------------------------------------
// File identity + local paths.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
/// ---------------------------------------------------------------------------
/// File identity + local paths.
/// ---------------------------------------------------------------------------
struct FileIdentity {
    device: u64,
    inode: u64,
    mode: u32,
    size: u64,
    mtime_ns: u64,
    ctime_ns: u64,
    replaceable: bool,
}

fn inspect_file_identity(path: &Path) -> Result<Option<FileIdentity>, io::Error> {
    match std::fs::symlink_metadata(path) {
        Ok(stats) => Ok(Some(file_identity(&stats))),
        Err(error) if is_missing(&error) => Ok(None),
        Err(error) => Err(error),
    }
}
#[must_use]
fn file_identity(stats: &std::fs::Metadata) -> FileIdentity {
    FileIdentity {
        device: file_device(stats),
        inode: file_inode(stats),
        mode: file_mode(stats),
        size: stats.len(),
        mtime_ns: common_core::io::mtime_ns(stats),
        ctime_ns: common_core::io::ctime_ns(stats),
        replaceable: stats.is_file() || stats.is_symlink(),
    }
}
#[must_use]
fn same_file_identity(left: Option<&FileIdentity>, right: Option<&FileIdentity>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => {
            left.device == right.device
                && left.inode == right.inode
                && left.mode == right.mode
                && left.size == right.size
                && left.mtime_ns == right.mtime_ns
                && left.ctime_ns == right.ctime_ns
                && left.replaceable == right.replaceable
        }
        (Some(_), None) | (None, Some(_)) => false,
    }
}

/// Lexically resolve `local` under `root`, rejecting cache escapes without
/// touching the filesystem (mirrors the upstream containment check).
pub(crate) fn safe_local_path(root: &Path, local: &str) -> Result<PathBuf, ArtifactError> {
    let mut normalized = PathBuf::new();
    for component in Path::new(&local.replace('\\', "/")).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    return Err(invalid_input(format!(
                        "Local artifact path escapes cache: '{local}'"
                    )));
                }
            }
            Component::Normal(segment) => normalized.push(segment),
            Component::RootDir | Component::Prefix(_) => {
                return Err(invalid_input(format!(
                    "Local artifact path escapes cache: '{local}'"
                )));
            }
        }
    }
    Ok(root.join(normalized))
}
#[must_use]
fn partial_path(destination: &Path) -> PathBuf {
    destination.with_file_name(format!(
        "{}..part-{}-{}",
        destination
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        std::process::id(),
        now_ms()
    ))
}

#[cfg(unix)]
#[must_use]
fn file_device(metadata: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt as _;
    metadata.dev()
}

#[cfg(unix)]
#[must_use]
fn file_inode(metadata: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt as _;
    metadata.ino()
}

#[cfg(unix)]
#[must_use]
fn file_mode(metadata: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::MetadataExt as _;
    metadata.mode()
}

#[cfg(not(unix))]
#[must_use]
fn file_device(_metadata: &std::fs::Metadata) -> u64 {
    0
}

#[cfg(not(unix))]
#[must_use]
fn file_inode(_metadata: &std::fs::Metadata) -> u64 {
    0
}

#[cfg(not(unix))]
#[must_use]
fn file_mode(_metadata: &std::fs::Metadata) -> u32 {
    0
}
#[must_use]
pub(crate) fn is_missing(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::NotFound)
}
#[must_use]
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as u64)
}
