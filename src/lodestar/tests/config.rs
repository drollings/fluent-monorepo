//! Runtime-settings tests: shared-file shape tolerance, precedence
//! (workspace beats user beats defaults), fail-closed blanks, and
//! transport-aware role resolution. Hermetic: tempdirs plus an
//! injectable user candidate, never the ambient home directory.

use super::config::{
    find_config_file_with, load_config_with, resolve_role, resolve_state_dir, ConfigTransport,
    LodestarConfig,
};
use std::path::PathBuf;

fn write(path: &std::path::Path, body: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("mkdirs");
    }
    std::fs::write(path, body).expect("write");
}

fn guidance_shaped(providers: &str, models: &str, extra: &str) -> String {
    format!(
        r#"{{"version": "1", "guidance_dir": ".guidance-context",
"skills_dir": "doc/skills", "lanes": {{}}, "policy": {{}},
"providers": {providers}, "models": {models}{extra}}}"#
    )
}

fn default_shaped(extra: &str) -> String {
    guidance_shaped(
        r#"{"llama": {"base_url": "http://localhost:8080", "chat_endpoint": "/v1/chat/completions", "enabled": true, "timeout_ms": 30000, "transport": "chat"}}"#,
        r#"{"default": "llama:code", "decision": "llama:decision"}"#,
        extra,
    )
}

#[test]
fn workspace_file_beats_user_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ws = dir.path().join("ws");
    let user = dir.path().join("user.json");
    write(
        &ws.join(".guidance-context.json"),
        &default_shaped(r#","state_dir": "ws-state""#),
    );
    write(&user, &default_shaped(r#","state_dir": "user-state""#));
    let found = find_config_file_with(&ws, Some(user)).expect("workspace wins");
    assert_eq!(found, ws.join(".guidance-context.json"));
    let config = load_config_with(&ws, None).expect("loads");
    assert_eq!(
        config.state_dir,
        Some(PathBuf::from("ws-state")),
        "workspace file wins without a user candidate"
    );
}

#[test]
fn user_file_used_when_workspace_missing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).expect("mkdirs");
    let user = dir.path().join("user.json");
    write(&user, &default_shaped(""));
    let found = find_config_file_with(&ws, Some(user.clone())).expect("user fallback");
    assert_eq!(found, user);
    let config = load_config_with(&ws, Some(user)).expect("loads");
    assert!(config.providers.contains_key("llama"));
}

#[test]
fn missing_files_fall_back_to_fail_closed_defaults() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).expect("mkdirs");
    assert!(find_config_file_with(&ws, None).is_none());
    let config = load_config_with(&ws, None).expect("defaults");
    assert!(config.providers.is_empty());
    assert!(resolve_role(&config, "decision", ConfigTransport::SystemOne).is_none());
}

#[test]
fn malformed_file_errors_loudly() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ws = dir.path().join("ws");
    write(&ws.join(".guidance-context.json"), "{not json");
    assert!(load_config_with(&ws, None).is_err());
}

#[test]
fn decision_role_resolves_systemone_provider() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ws = dir.path().join("ws");
    write(
        &ws.join(".guidance-context.json"),
        &guidance_shaped(
            r#"{"llama": {"base_url": "http://localhost:8080", "enabled": true, "timeout_ms": 45000, "transport": "systemone"}}"#,
            r#"{"default": "llama:code", "decision": "llama:decision"}"#,
            "",
        ),
    );
    let config = load_config_with(&ws, None).expect("loads");
    let endpoint = resolve_role(&config, "decision", ConfigTransport::SystemOne)
        .expect("decision resolves");
    assert_eq!(endpoint.base_url, "http://localhost:8080");
    assert_eq!(endpoint.model, "decision");
    assert_eq!(
        endpoint.timeout,
        std::time::Duration::from_secs(45)
    );
}

#[test]
fn role_resolution_is_fail_closed() {
    let mut config = LodestarConfig::default();
    // Disabled provider never resolves, even with a matching role.
    config.providers.insert(
        "llama".to_string(),
        super::config::ConfigProvider {
            base_url: "http://localhost:8080".to_string(),
            enabled: false,
            timeout: std::time::Duration::from_secs(30),
            transport: ConfigTransport::SystemOne,
        },
    );
    config
        .models
        .insert("decision".to_string(), "llama:decision".to_string());
    assert!(resolve_role(&config, "decision", ConfigTransport::SystemOne).is_none());
    // Transport mismatch never resolves: a chat provider cannot back
    // the systemone role, and vice versa.
    let mut chat_only = LodestarConfig::default();
    chat_only.providers.insert(
        "llama".to_string(),
        super::config::ConfigProvider {
            base_url: "http://localhost:8080".to_string(),
            enabled: true,
            timeout: std::time::Duration::from_secs(30),
            transport: ConfigTransport::Chat,
        },
    );
    chat_only
        .models
        .insert("decision".to_string(), "llama:decision".to_string());
    assert!(resolve_role(&chat_only, "decision", ConfigTransport::SystemOne).is_none());
    assert!(resolve_role(&chat_only, "decision", ConfigTransport::Chat).is_some());
    // Blank model references and unknown providers never resolve.
    let mut blank = LodestarConfig::default();
    blank.models.insert("decision".to_string(), String::new());
    assert!(resolve_role(&blank, "decision", ConfigTransport::SystemOne).is_none());
    let mut ghost = LodestarConfig::default();
    ghost
        .models
        .insert("decision".to_string(), "ghost:decision".to_string());
    assert!(resolve_role(&ghost, "decision", ConfigTransport::SystemOne).is_none());
    // Bare names without a provider never resolve.
    let mut bare = LodestarConfig::default();
    bare.models
        .insert("decision".to_string(), "decision".to_string());
    assert!(resolve_role(&bare, "decision", ConfigTransport::SystemOne).is_none());
}

#[test]
fn state_dir_resolution_prefers_absolute() {
    let ws = PathBuf::from("/ws");
    assert_eq!(
        resolve_state_dir(
            Some(&PathBuf::from("/abs/state")),
            &ws,
            PathBuf::from("default")
        ),
        PathBuf::from("/abs/state")
    );
    assert_eq!(
        resolve_state_dir(Some(&PathBuf::from("rel/state")), &ws, PathBuf::from("d")),
        PathBuf::from("/ws/rel/state")
    );
    assert_eq!(
        resolve_state_dir(None, &ws, PathBuf::from("d")),
        PathBuf::from("d")
    );
}
