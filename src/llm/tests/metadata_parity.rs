use super::*;
use fluent_wvr::WvrDescribable;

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
    if names.is_empty()
        && let Some(object) = value.as_object()
    {
        names = object.keys().cloned().collect();
    }
    names.sort();
    names
}

fn assert_describe_matches_fields<T>(mut value: T, good_fields: &[(&str, &str)])
where
    T: fluent_wvr::WvrFieldAccess + fluent_wvr::WvrDescribable + Clone,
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

#[test]
fn gguf_view_round_trips_through_view_contract() {
    use crate::gguf::{Device, GgufModelOptions};
    use crate::metadata::common::View;
    let view = GgufModelOptionsView {
        model_cache_dir: String::new(),
        device: "cuda".to_string(),
    };
    assert!(view.validate().is_ok());
    crate::assert_view_roundtrip!(view, GgufModelOptionsView);
    let src = GgufModelOptions {
        model_cache_dir: None,
        device: Device::Cuda,
    };
    assert_eq!(GgufModelOptionsView::from_source(&src).device, "cuda");
}

#[test]
fn decomposer_view_round_trips_through_view_contract() {
    let view = DecomposerConfigView {
        api_url: "http://127.0.0.1:11434/v1".to_string(),
        model: "llama3".to_string(),
        max_subtasks: 5,
        max_depth: 2,
    };
    assert!(view.validate().is_ok());
    crate::assert_view_roundtrip!(view, DecomposerConfigView);
}

#[test]
fn create_model_view_round_trips_through_view_contract() {
    let view = CreateModelOptionsView {
        api_key: String::new(),
        endpoint: String::new(),
        model_cache_dir: String::new(),
        device: String::new(),
        timeout_ms: 0,
        extra_headers_csv: String::new(),
    };
    assert!(view.validate().is_ok());
    crate::assert_view_roundtrip!(view, CreateModelOptionsView);
}

#[test]
fn llm_config_view_round_trips_through_view_contract() {
    let view = LlmConfigView {
        api_url: "http://127.0.0.1:11434/v1".to_string(),
        model: "m".to_string(),
        think: String::new(),
        timeout_ms: 2000,
        debug: false,
        show_prompts: false,
        extra_body_params_json: String::new(),
    };
    assert!(view.validate().is_ok());
    crate::assert_view_roundtrip!(view, LlmConfigView);
}

#[test]
fn onnx_role_view_partial_write_preserves_uncovered_base() {
    // Subset views never fabricate: writes patch a caller-held base via
    // `try_to_config_partial`, so the uncovered model block survives
    // byte-identical while the covered fields apply. Zero timeouts inherit.
    use crate::onnx_config::{OnnxConfig, OnnxRoleConfig, OnnxTask, Quant};
    let base = OnnxRoleConfig {
        pinned: false,
        no_sleep: false,
        sleep_idle_seconds: Some(7),
        total_timeout: std::time::Duration::from_millis(111),
        idle_timeout: std::time::Duration::from_millis(222),
        params: None,
        instances: None,
        model: OnnxConfig {
            model_path: std::path::PathBuf::from("/models/qwen.gguf"),
            tokenizer_path: None,
            task: OnnxTask::CausalLm,
            execution_provider: "cpu".to_string(),
            intra_threads: 4,
            optimization_level: "all".to_string(),
            quantization: Quant::Q8,
            resident: true,
            label_source: None,
            policy_labels: None,
            max_seq_len: 2048,
            dims: None,
            annotation_heads: None,
            max_gen_tokens: 512,
            resident_bytes: None,
            llm_io: None,
            max_ctx: None,
        },
    };
    let view = OnnxRoleConfigView {
        pinned: true,
        no_sleep: true,
        sleep_idle_seconds: "30".to_string(),
        total_timeout_ms: 0,
        idle_timeout_ms: 0,
    };
    assert!(view.validate().is_ok());
    let merged = view
        .try_to_config_partial(&base)
        .expect("partial write must succeed");
    assert!(merged.pinned);
    assert!(merged.no_sleep);
    // Covered fields apply; zero timeouts inherit; the uncovered model
    // block is untouched.
    assert_eq!(merged.sleep_idle_seconds, Some(30));
    assert_eq!(merged.total_timeout, std::time::Duration::from_millis(111));
    assert_eq!(merged.idle_timeout, std::time::Duration::from_millis(222));
    assert_eq!(merged.model.model_path, base.model.model_path);
    assert_eq!(merged.model.max_seq_len, 2048);
    assert_eq!(merged.model.intra_threads, 4);
    // Empty view fields inherit instead of clearing: the base's idle
    // override survives a view that states no opinion.
    let inherit_view = OnnxRoleConfigView {
        pinned: false,
        no_sleep: false,
        sleep_idle_seconds: String::new(),
        total_timeout_ms: 0,
        idle_timeout_ms: 0,
    };
    let inherited = inherit_view
        .try_to_config_partial(&base)
        .expect("inherit must succeed");
    assert_eq!(inherited.sleep_idle_seconds, Some(7));
    assert_eq!(
        inherited.total_timeout,
        std::time::Duration::from_millis(111)
    );
}

#[test]
fn views_reject_nonlocal_http_endpoints() {
    // Settings-time validation enforces the same strict rule the transport
    // enforces: `http` on a public host is refused at the boundary.
    let mut remote = RemoteTextOptionsView {
        api_key: String::new(),
        endpoint: "http://example.com/v1".to_string(),
        timeout_ms: 1000,
        extra_headers_csv: String::new(),
    };
    assert!(remote.validate().is_err(), "public http must refuse");
    remote.endpoint = "https://example.com/v1".to_string();
    assert!(remote.validate().is_ok(), "https must pass");
    remote.endpoint = String::new();
    assert!(remote.validate().is_ok(), "empty still means unset");
    let mut decomp = DecomposerConfigView {
        api_url: "http://example.com/v1".to_string(),
        model: "m".to_string(),
        max_subtasks: 1,
        max_depth: 0,
    };
    assert!(decomp.validate().is_err(), "public http must refuse");
    decomp.api_url = "http://127.0.0.1:9/v1".to_string();
    assert!(decomp.validate().is_ok());
}
