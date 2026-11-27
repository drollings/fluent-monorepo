//! Embed policy pins: off by default, explicit opt-in.
use crate::config::EmbedPolicy;

#[test]
fn embed_policy_defaults_off() {
    let cfg = crate::config::ProjectConfig::default();
    assert_eq!(cfg.embed_policy, EmbedPolicy::Off);
}

#[test]
fn embed_policy_parses_all_forms() {
    let cfg: crate::config::ProjectConfig =
        serde_json::from_str(r#"{"embed_policy":"all"}"#).expect("parse");
    assert_eq!(cfg.embed_policy, EmbedPolicy::All);
    let cfg: crate::config::ProjectConfig =
        serde_json::from_str(r#"{"embed_policy":"changed"}"#).expect("parse");
    assert_eq!(cfg.embed_policy, EmbedPolicy::Changed);
}

#[test]
fn embed_unchanged_requires_a_stored_vector() {
    use crate::index_pipeline::embed_unchanged;
    use crate::query::search_db::EmbeddingStatusRecord;
    let row = |status: &str| EmbeddingStatusRecord {
        fragment_id: "f".to_string(),
        input_hash: "h".to_string(),
        embedder: "e:1".to_string(),
        status: status.to_string(),
        reason: String::new(),
        updated_at: 0,
    };
    // Ready + same bytes + same embedder + stored vector: skip.
    assert!(embed_unchanged(
        Some(&row("ready")),
        "h",
        "e:1",
        false,
        true
    ));
    // Same receipt but the vector row is gone (vector-less commit):
    // must re-embed, never skip. This is the silent-loss pin.
    assert!(!embed_unchanged(
        Some(&row("ready")),
        "h",
        "e:1",
        false,
        false
    ));
    // Failed/skipped keep their existing skip semantics (retry
    // policy untouched): vector presence does not change them.
    assert!(embed_unchanged(
        Some(&row("failed")),
        "h",
        "e:1",
        false,
        false
    ));
    assert!(embed_unchanged(
        Some(&row("skipped")),
        "h",
        "e:1",
        false,
        false
    ));
    assert!(embed_unchanged(
        Some(&row("failed")),
        "h",
        "e:1",
        false,
        true
    ));
    // Rescope-all and mismatches always re-embed.
    assert!(!embed_unchanged(
        Some(&row("ready")),
        "h",
        "e:1",
        true,
        true
    ));
    assert!(!embed_unchanged(
        Some(&row("ready")),
        "other",
        "e:1",
        false,
        true
    ));
    assert!(!embed_unchanged(
        Some(&row("ready")),
        "h",
        "other:1",
        false,
        true
    ));
    assert!(!embed_unchanged(None, "h", "e:1", false, true));
}
