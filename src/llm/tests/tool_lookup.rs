use super::*;
use crate::metadata::{
    CatalogEntryView, CreateModelOptionsView, DecomposerConfigView, GgufModelOptionsView,
    OnnxRoleConfigView, RemoteTextOptionsView,
};
use crate::tool::ToolDescribe;

fn sample_catalog() -> ToolCatalog {
    let remote = RemoteTextOptionsView {
        api_key: String::new(),
        endpoint: "http://127.0.0.1:9/v1".to_string(),
        timeout_ms: 1000,
        extra_headers_csv: String::new(),
    };
    let gguf = GgufModelOptionsView {
        model_cache_dir: String::new(),
        device: "cpu".to_string(),
    };
    let onnx = OnnxRoleConfigView {
        pinned: false,
        no_sleep: false,
        sleep_idle_seconds: String::new(),
        total_timeout_ms: 0,
        idle_timeout_ms: 0,
    };
    let decomp = DecomposerConfigView {
        api_url: "http://127.0.0.1:9/v1".to_string(),
        model: "llama3".to_string(),
        max_subtasks: 5,
        max_depth: 2,
    };
    let create = CreateModelOptionsView {
        api_key: String::new(),
        endpoint: String::new(),
        model_cache_dir: String::new(),
        device: String::new(),
        timeout_ms: 0,
        extra_headers_csv: String::new(),
    };
    let catalog = CatalogEntryView {
        reference: "r".to_string(),
        backend: "remote".to_string(),
        provider: "p".to_string(),
        model: "m".to_string(),
        dimension: 8,
        metric: "cosine".to_string(),
        max_batch_size: 1,
    };
    let items: &[(&str, &dyn ToolDescribe)] = &[
        ("remote.options", &remote),
        ("gguf.options", &gguf),
        ("onnx.role", &onnx),
        ("decomposer", &decomp),
        ("create_model", &create),
        ("catalog.entry", &catalog),
    ];
    ToolCatalog::from_describables(items)
}

#[test]
fn lookup_answers_known_and_rejects_unknown() {
    let catalog = sample_catalog();
    let schema = catalog.lookup("decomposer").expect("known tool");
    assert!(schema.get("properties").is_some());
    assert!(catalog.lookup("nope").is_err());
}

#[test]
fn describe_equals_mcp_schema_golden() {
    let catalog = sample_catalog();
    let list = catalog.list_tools();
    let array = list.as_array().expect("list_tools is array");
    assert_eq!(array.len(), 6);
    for entry in array {
        assert!(entry.get("name").and_then(|name| name.as_str()).is_some());
        assert!(entry.get("inputSchema").is_some());
    }
    let decomp = catalog.lookup("decomposer").unwrap().to_string();
    let via_list = array
        .iter()
        .find(|entry| entry.get("name").and_then(|name| name.as_str()) == Some("decomposer"))
        .and_then(|entry| entry.get("inputSchema"))
        .expect("mcp entry")
        .to_string();
    assert_eq!(decomp, via_list);
}
