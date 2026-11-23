use super::super::config::{
    calibration_path, default_decision_role, generative_endpoint, load_config, ModelRole,
    ModelTransport, ProjectConfig, Provider,
};

fn provider(base: &str, enabled: bool) -> Provider {
    Provider {
        base_url: base.to_string(),
        chat_endpoint: "/v1/chat/completions".to_string(),
        enabled,
        timeout: std::time::Duration::from_millis(5000),
        max_tokens: Some(1024),
        transport: ModelTransport::Chat,
    }
}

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
fn provider_capacity_defaults_are_fail_closed() {
    let dir = fluent_wvr_testutil::tempdir();
    std::fs::create_dir_all(dir.path().join(".guidance")).expect("dir");
    std::fs::write(
        dir.path().join(".guidance/guidance-config.json"),
        r#"{"providers": {"llama": {"base_url": "http://127.0.0.1:9", "chat_endpoint": "/v1/chat/completions"}}}"#,
    )
    .expect("write");
    // No `enabled` key and no `models.default`: nothing resolves.
    let config = load_config(dir.path()).expect("load");
    let provided = config.providers.get("llama").expect("provider parses");
    assert!(!provided.enabled, "providers default to disabled");
    assert!(generative_endpoint(&config).is_none());
}

#[test]
fn generative_resolves_from_providers_plus_models_record() {
    let dir = fluent_wvr_testutil::tempdir();
    std::fs::create_dir_all(dir.path().join(".guidance")).expect("dir");
    std::fs::write(
        dir.path().join(".guidance/guidance-config.json"),
        r#"{
            "providers": {"llama": {"base_url": "http://127.0.0.1:10", "chat_endpoint": "/v1/chat/completions", "enabled": true, "timeout_ms": 5000, "max_tokens": 1024, "transport": "chat"}},
            "models": {"default": "llama:test-code"}
        }"#,
    )
    .expect("config");
    let config = load_config(dir.path()).expect("load");
    let resolved = generative_endpoint(&config).expect("resolves");
    assert_eq!(resolved.base_url, "http://127.0.0.1:10");
    assert_eq!(resolved.model, "test-code");
    assert_eq!(resolved.timeout, std::time::Duration::from_millis(5000));
    assert_eq!(resolved.max_tokens, Some(1024));
}

#[test]
fn models_record_selects_which_model_is_used() {
    let dir = fluent_wvr_testutil::tempdir();
    std::fs::create_dir_all(dir.path().join(".guidance")).expect("dir");
    std::fs::write(
        dir.path().join(".guidance/guidance-config.json"),
        r#"{
            "providers": {"llama": {"base_url": "http://127.0.0.1:10", "chat_endpoint": "/v1/chat/completions", "enabled": true}},
            "models": {"default": "llama:first"}
        }"#,
    )
    .expect("config");
    let config = load_config(dir.path()).expect("load");
    assert_eq!(
        generative_endpoint(&config).expect("resolves").model,
        "first"
    );
}

#[test]
fn disabled_unknown_or_mismatched_provider_resolves_to_none() {
    // Disabled provider: explicit off is fail-closed.
    let mut providers = std::collections::HashMap::new();
    providers.insert("llama".to_string(), provider("http://127.0.0.1:10", false));
    let mut models = std::collections::HashMap::new();
    models.insert("default".to_string(), "llama:code".to_string());
    let config = ProjectConfig::builder()
        .providers(providers)
        .models(models)
        .build();
    assert!(generative_endpoint(&config).is_none());

    // Unknown provider name: fail-closed, never a guessed endpoint.
    let mut models = std::collections::HashMap::new();
    models.insert("default".to_string(), "missing:code".to_string());
    let config = ProjectConfig::builder().models(models).build();
    assert!(generative_endpoint(&config).is_none());

    // Blank model reference: nothing to resolve.
    let config = ProjectConfig::builder().build();
    assert!(generative_endpoint(&config).is_none());
}

#[test]
fn non_chat_provider_transport_never_serves_synthesis() {
    let mut providers = std::collections::HashMap::new();
    let mut system = provider("http://127.0.0.1:10", true);
    system.transport = ModelTransport::SystemOne;
    providers.insert("sys".to_string(), system);
    let mut models = std::collections::HashMap::new();
    models.insert("default".to_string(), "sys:code".to_string());
    let config = ProjectConfig::builder()
        .providers(providers)
        .models(models)
        .build();
    assert!(generative_endpoint(&config).is_none());
}

#[test]
fn legacy_generative_object_applies_only_when_models_record_is_blank() {
    // Old files keep working: with no models.default, the legacy
    // object is honored (deprecated).
    let dir = fluent_wvr_testutil::tempdir();
    std::fs::create_dir_all(dir.path().join(".guidance")).expect("dir");
    std::fs::write(
        dir.path().join(".guidance/guidance-config.json"),
        r#"{"generative": {"base_url": "http://127.0.0.1:11", "model": "legacy-code", "timeout_ms": 7000, "enabled": true, "transport": "chat"}}"#,
    )
    .expect("config");
    let config = load_config(dir.path()).expect("load");
    let resolved = generative_endpoint(&config).expect("legacy fallback resolves");
    assert_eq!(resolved.base_url, "http://127.0.0.1:11");
    assert_eq!(resolved.model, "legacy-code");

    // The models record wins when both are present: selection comes
    // from providers plus models, never the legacy object.
    let dir = fluent_wvr_testutil::tempdir();
    std::fs::create_dir_all(dir.path().join(".guidance")).expect("dir");
    std::fs::write(
        dir.path().join(".guidance/guidance-config.json"),
        r#"{
            "providers": {"llama": {"base_url": "http://127.0.0.1:10", "chat_endpoint": "/v1/chat/completions", "enabled": true}},
            "models": {"default": "llama:new-code"},
            "generative": {"base_url": "http://127.0.0.1:11", "model": "legacy-code", "enabled": true}
        }"#,
    )
    .expect("config");
    let config = load_config(dir.path()).expect("load");
    let resolved = generative_endpoint(&config).expect("resolves");
    assert_eq!(resolved.base_url, "http://127.0.0.1:10");
    assert_eq!(resolved.model, "new-code");
}

#[test]
fn legacy_generative_object_is_not_reserialized() {
    let raw = r#"{
        "generative": {"base_url": "http://127.0.0.1:11", "model": "legacy-code", "enabled": true}
    }"#;
    let config: ProjectConfig = serde_json::from_str(raw).expect("parse");
    assert!(config.legacy_generative.is_some());
    let back = serde_json::to_value(&config).expect("serialize");
    assert!(
        back.get("generative").is_none(),
        "round-trip drops the deprecated object"
    );
}

#[test]
fn decision_role_still_resolves_independently() {
    let dir = fluent_wvr_testutil::tempdir();
    std::fs::create_dir_all(dir.path().join(".guidance")).expect("dir");
    std::fs::write(
        dir.path().join(".guidance/guidance-config.json"),
        r#"{
            "decision": {"base_url": "http://127.0.0.1:9", "model": "test-decision", "timeout_ms": 5000, "enabled": true, "transport": "system_one"},
            "providers": {"llama": {"base_url": "http://127.0.0.1:10", "chat_endpoint": "/v1/chat/completions", "enabled": true}},
            "models": {"default": "llama:test-code"}
        }"#,
    )
    .expect("config");
    let config = load_config(dir.path()).expect("load");
    assert_ne!(
        config.decision.base_url,
        generative_endpoint(&config).expect("generative resolves").base_url
    );
    assert!(config.decision.endpoint().is_some());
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
        "decision_thresholds": {"intent": {"act": 0.9, "review": 0.7}},
        "calibration_registry": ".guidance/calibration.json"
    }"#;
    let config: ProjectConfig = serde_json::from_str(raw).expect("parse");
    assert!(!config.decision.enabled);
    let thresholds = config
        .decision_thresholds
        .get("intent")
        .expect("threshold entry");
    assert!((thresholds.act - 0.9).abs() < f64::EPSILON);
    let back = serde_json::to_value(&config).expect("serialize");
    assert_eq!(back["decision"]["model"], serde_json::json!("other"));
}

#[test]
fn legacy_models_map_still_resolves_decision_role() {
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
}

#[test]
fn explicit_decision_wins_over_legacy_map() {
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
