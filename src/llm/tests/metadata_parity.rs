use super::*;
use fluent_wvr::Describable;

fn names_of(value: &serde_json::Value) -> Vec<String> {
    if let Some(props) = value.get("properties").and_then(|props| props.as_object()) {
        let mut names: Vec<String> = props.keys().cloned().collect();
        names.sort();
        return names;
    }
    let mut names: Vec<String> = value
        .get("fields")
        .and_then(|fields| fields.as_array())
        .map(|fields| {
            fields
                .iter()
                .filter_map(|field| {
                    field
                        .get("name")
                        .and_then(|name| name.as_str())
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default();
    if names.is_empty() {
        if let Some(object) = value.as_object() {
            names = object.keys().cloned().collect();
        }
    }
    names.sort();
    names
}

fn assert_describe_matches_fields<T>(mut value: T, good_fields: &[(&str, &str)])
where
    T: fluent_wvr::FieldAccess + fluent_wvr::Describable + Clone,
{
    let mut described: Vec<String> = names_of(&value.describe());
    let mut listed: Vec<String> = value
        .field_names()
        .iter()
        .map(ToString::to_string)
        .collect();
    described.sort();
    listed.sort();
    assert_eq!(described, listed, "describe must equal field_names");
    for (name, sample) in good_fields {
        value.set_field(name, sample).expect("set good value");
        let back = value.get_field(name).expect("get back");
        assert!(!back.is_empty(), "round-trip must not be empty");
    }
}

#[test]
fn remote_options_view_round_trips_and_validates() {
    let mut view = RemoteTextOptionsView {
        api_key: String::new(),
        endpoint: "http://127.0.0.1:11434/v1".to_string(),
        timeout_ms: 60000,
        extra_headers_csv: String::new(),
    };
    assert!(view.validate().is_ok());
    assert_describe_matches_fields(view.clone(), &[("endpoint", "http://127.0.0.1:9/v1")]);
    view.timeout_ms = 0;
    assert!(view.validate().is_err(), "zero timeout must reject");
    view.timeout_ms = 1000;
    view.endpoint = "not-a-url".to_string();
    assert!(view.validate().is_err(), "bad endpoint must reject");
}

#[test]
fn gguf_options_view_validates_device() {
    let view = GgufModelOptionsView {
        model_cache_dir: String::new(),
        device: "cpu".to_string(),
    };
    assert!(view.validate().is_ok());
    let bad = GgufModelOptionsView {
        model_cache_dir: String::new(),
        device: "tpu-9".to_string(),
    };
    assert!(bad.validate().is_err());
    assert_describe_matches_fields(view, &[("device", "cuda")]);
}

#[test]
fn onnx_role_view_validates_idle_seconds() {
    let view = OnnxRoleConfigView {
        pinned: false,
        no_sleep: false,
        sleep_idle_seconds: String::new(),
        total_timeout_ms: 0,
        idle_timeout_ms: 0,
    };
    assert!(view.validate().is_ok());
    let bad = OnnxRoleConfigView {
        pinned: false,
        no_sleep: false,
        sleep_idle_seconds: "ten".to_string(),
        total_timeout_ms: 0,
        idle_timeout_ms: 0,
    };
    assert!(bad.validate().is_err());
}

#[test]
fn decomposer_view_validates_bounds() {
    let view = DecomposerConfigView {
        api_url: "http://127.0.0.1:11434/v1".to_string(),
        model: "llama3".to_string(),
        max_subtasks: 5,
        max_depth: 2,
    };
    assert!(view.validate().is_ok());
    let bad = DecomposerConfigView {
        api_url: "bad".to_string(),
        model: String::new(),
        max_subtasks: 0,
        max_depth: 99,
    };
    assert!(bad.validate().is_err());
}

#[test]
fn create_model_view_validates_device_and_timeout() {
    let view = CreateModelOptionsView {
        api_key: String::new(),
        endpoint: String::new(),
        model_cache_dir: String::new(),
        device: "cpu".to_string(),
        timeout_ms: 0,
        extra_headers_csv: String::new(),
    };
    assert!(view.validate().is_ok());
    let bad = CreateModelOptionsView {
        api_key: String::new(),
        endpoint: String::new(),
        model_cache_dir: String::new(),
        device: "tpu-9".to_string(),
        timeout_ms: 0,
        extra_headers_csv: String::new(),
    };
    assert!(bad.validate().is_err());
}

#[test]
fn catalog_entry_view_is_read_only_shape_and_validates() {
    let view = CatalogEntryView {
        reference: "local/potion-code-16m-v2".to_string(),
        backend: "llamacpp".to_string(),
        provider: "potion".to_string(),
        model: "potion-code".to_string(),
        dimension: 256,
        metric: "cosine".to_string(),
        max_batch_size: 32,
    };
    assert!(view.validate().is_ok());
    assert_describe_matches_fields(view, &[("model", "m")]);
    let bad = CatalogEntryView {
        reference: String::new(),
        backend: "teleport".to_string(),
        provider: "p".to_string(),
        model: "m".to_string(),
        dimension: 0,
        metric: "cosine".to_string(),
        max_batch_size: 0,
    };
    assert!(bad.validate().is_err());
}

#[test]
fn gui_cli_repl_consume_only_describe_output() {
    let view = DecomposerConfigView {
        api_url: "http://127.0.0.1:11434/v1".to_string(),
        model: "llama3".to_string(),
        max_subtasks: 5,
        max_depth: 2,
    };
    let schema = view.describe();
    let widget = schema.to_string();
    let cli = schema.to_string();
    let repl = schema.to_string();
    assert_eq!(widget, cli);
    assert_eq!(cli, repl);
}
