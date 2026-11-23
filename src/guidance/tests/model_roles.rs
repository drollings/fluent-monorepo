use super::super::config::{
    calibration_path, default_decision_role, default_generative_role, load_config, ModelRole,
    ModelTransport, ProjectConfig,
};

#[test]
fn decision_role_defaults_are_fail_closed() {
    let role = default_decision_role();
    assert!(!role.enabled);
    assert!(role.base_url.is_empty());
    assert!(role.model.is_empty());
    assert!(!role.timeout.is_zero());
    assert_eq!(role.transport, ModelTransport::SystemOne);
    assert!(role.endpoint().is_none());
}

#[test]
fn generative_role_defaults_are_fail_closed() {
    let role = default_generative_role();
    assert!(!role.enabled);
    assert!(role.base_url.is_empty());
    assert!(role.model.is_empty());
    assert!(!role.timeout.is_zero());
    assert_eq!(role.transport, ModelTransport::Chat);
    assert_eq!(role.max_tokens, Some(2048));
    assert!(role.endpoint().is_none());
}

#[test]
fn roles_are_independently_addressable_when_configured() {
    let dir = fluent_wvr_testutil::tempdir();
    std::fs::create_dir_all(dir.path().join(".guidance")).expect("dir");
    std::fs::write(
        dir.path().join(".guidance/guidance-config.json"),
        r#"{
            "decision": {"base_url": "http://127.0.0.1:9", "model": "test-decision", "timeout_ms": 5000, "enabled": true, "transport": "system_one"},
            "generative": {"base_url": "http://127.0.0.1:10", "model": "test-code", "timeout_ms": 5000, "enabled": true, "transport": "chat"}
        }"#,
    )
    .expect("config");
    let config = load_config(dir.path()).expect("load");
    assert_ne!(config.decision.base_url, config.generative.base_url);
    assert_ne!(config.decision.model, config.generative.model);
    assert!(config.decision.endpoint().is_some());
    assert!(config.generative.endpoint().is_some());
}

#[test]
fn disabled_role_resolves_to_no_endpoint() {
    let role = ModelRole {
        enabled: false,
        ..default_decision_role()
    };
    assert!(role.endpoint().is_none());
    let role = ModelRole {
        base_url: "http://127.0.0.1:9".to_string(),
        model: "test-decision".to_string(),
        enabled: true,
        ..default_decision_role()
    };
    let (url, model) = role.endpoint().expect("enabled role resolves");
    assert_eq!(url, "http://127.0.0.1:9");
    assert_eq!(model, "test-decision");
}

#[test]
fn blank_role_resolves_to_no_endpoint() {
    let role = default_decision_role();
    assert!(role.endpoint().is_none());
    let role = ModelRole {
        base_url: "http://127.0.0.1:9".to_string(),
        model: String::new(),
        enabled: true,
        ..default_decision_role()
    };
    assert!(role.endpoint().is_none());
}

#[test]
fn role_block_parses_and_round_trips() {
    let raw = r#"{
        "decision": {"base_url": "http://decision-model.test:9", "model": "other", "timeout_ms": 5000, "enabled": false},
        "generative": {"model": "test-code"},
        "decision_thresholds": {"intent": {"act": 0.9, "review": 0.7}},
        "calibration_registry": ".guidance/calibration.json"
    }"#;
    let config: ProjectConfig = serde_json::from_str(raw).expect("parse");
    assert!(!config.decision.enabled);
    assert_eq!(config.generative.base_url, "");
    let thresholds = config
        .decision_thresholds
        .get("intent")
        .expect("threshold entry");
    assert!((thresholds.act - 0.9).abs() < f64::EPSILON);
    let back = serde_json::to_value(&config).expect("serialize");
    assert_eq!(back["decision"]["model"], serde_json::json!("other"));
}

#[test]
fn legacy_models_map_resolves_into_roles() {
    let dir = fluent_wvr_testutil::tempdir();
    std::fs::create_dir_all(dir.path().join(".guidance")).expect("dir");
    std::fs::write(
        dir.path().join(".guidance/guidance-config.json"),
        r#"{
            "providers": {"llama": {"base_url": "http://127.0.0.1:9", "chat_endpoint": "/v1/chat/completions"}},
            "models": {"decision": "llama:test-decision", "default": "llama:test-code"}
        }"#,
    )
    .expect("config");
    let config = load_config(dir.path()).expect("load");
    assert_eq!(config.decision.model, "test-decision");
    assert_eq!(config.decision.transport, ModelTransport::SystemOne);
    assert_eq!(config.decision.base_url, "http://127.0.0.1:9");
    assert_eq!(config.generative.model, "test-code");
    assert_eq!(config.generative.transport, ModelTransport::Chat);
}

#[test]
fn explicit_role_wins_over_legacy_map() {
    let dir = fluent_wvr_testutil::tempdir();
    std::fs::create_dir_all(dir.path().join(".guidance")).expect("dir");
    std::fs::write(
        dir.path().join(".guidance/guidance-config.json"),
        r#"{
            "models": {"decision": "llama:ignored"},
            "decision": {"model": "explicit", "transport": "chat"}
        }"#,
    )
    .expect("config");
    let config = load_config(dir.path()).expect("load");
    assert_eq!(config.decision.model, "explicit");
    assert_eq!(config.decision.transport, ModelTransport::Chat);
}

#[test]
fn calibration_path_is_workspace_relative() {
    let config = ProjectConfig::default();
    let path = calibration_path(&config, std::path::Path::new("/repo"));
    assert_eq!(
        path,
        std::path::PathBuf::from("/repo/.guidance/state/calibration.json")
    );
}
