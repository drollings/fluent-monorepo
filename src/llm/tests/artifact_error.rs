use super::*;

#[test]
fn fallback_allowed_covers_retryable_only() {
    let mk = |kind: FailureKind, status: Option<u16>| ArtifactDownloadError {
        message: "x".into(),
        kind,
        source: None,
        artifact: None,
        status,
    };
    assert!(mk(FailureKind::Network, None).fallback_allowed());
    assert!(mk(FailureKind::Timeout, None).fallback_allowed());
    assert!(mk(FailureKind::Integrity, None).fallback_allowed());
    assert!(mk(FailureKind::Http, Some(429)).fallback_allowed());
    assert!(!mk(FailureKind::Http, Some(400)).fallback_allowed());
    assert!(!mk(FailureKind::Filesystem, None).fallback_allowed());
}
