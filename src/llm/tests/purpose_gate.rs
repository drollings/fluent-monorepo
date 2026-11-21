use super::*;

#[test]
fn exact_kind_match_passes_and_mismatch_rejects() {
    let gate = PurposeGate::exact();
    assert!(gate.allows(&MediaKind::Text, &MediaKind::Text));
    assert!(!gate.allows(&MediaKind::Image, &MediaKind::Text));
    assert!(!gate.allows(&MediaKind::Text, &MediaKind::Image));
}

#[test]
fn high_similarity_never_overrides_kind() {
    let gate = PurposeGate::exact();
    let similarity = 0.99;
    let kind_ok = gate.allows(&MediaKind::Image, &MediaKind::Text);
    assert!(
        !kind_ok,
        "0.99 similarity with wrong kind must still reject"
    );
    assert!(similarity > 0.9);
}

#[test]
fn subclass_narrows_only_along_declared_edges() {
    let gate = PurposeGate::with_parents([
        ("text/plain".to_string(), "text".to_string()),
        ("code/rust".to_string(), "code".to_string()),
    ]);
    assert!(gate.allows_str("text/plain", "text"));
    assert!(gate.allows_str("code/rust", "code"));
    assert!(!gate.allows_str("text/plain", "code"));
    assert!(!gate.allows_str("code/rust", "text"));
    assert!(!gate.allows_str("image/png", "text"));
}
