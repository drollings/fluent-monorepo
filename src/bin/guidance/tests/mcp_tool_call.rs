//! `guidance_call_tool` dispatch: golden, rejection, and fallback.
//!
//! Fixture mirrors the workspace execution tests: two descriptors sharing
//! the token `invoices` (one query recalls both in name order), a table
//! runtime serving per-bytes markers, and a scripted decision backend (no
//! endpoints). The registry here is this process's own — the `None`
//! dispatcher test pins the fail-closed unconfigured path.

use super::*;
use fluent_llm::decision::{
    DecideBackend, Decision, DecisionError, FlowAsk, ScriptedDecideBackend,
};
use std::collections::HashMap;
use std::sync::Mutex;
use wasm_llm_tools::execution::SelectToolUnit;
use wasm_llm_tools::recall::ToolLibrary;
use wasm_llm_tools::selection::SelectionPolicy;

struct TableRuntime {
    table: Mutex<HashMap<Vec<u8>, Vec<u8>>>,
}

impl fluent_wasm_plugin::runtime::WasmRuntime for TableRuntime {
    fn load_plugin(
        &self,
        wasm_bytes: &[u8],
    ) -> Result<
        Box<dyn fluent_wasm_plugin::runtime::WasmPlugin>,
        fluent_wasm_plugin::runtime::WasmError,
    > {
        struct Marker(Vec<u8>);
        impl fluent_wasm_plugin::runtime::WasmPlugin for Marker {
            fn call(
                &mut self,
                _payload: &[u8],
            ) -> Result<Vec<u8>, fluent_wasm_plugin::runtime::WasmError> {
                Ok(self.0.clone())
            }
        }
        let output = if wasm_bytes == b"alpha-bytes" {
            b"ran-alpha".to_vec()
        } else if wasm_bytes == b"beta-bytes" {
            b"ran-beta".to_vec()
        } else {
            wasm_bytes.to_vec()
        };
        Ok(Box::new(Marker(output)))
    }

    fn load_plugin_from_file(
        &self,
        path: &std::path::Path,
    ) -> Result<
        Box<dyn fluent_wasm_plugin::runtime::WasmPlugin>,
        fluent_wasm_plugin::runtime::WasmError,
    > {
        let bytes = self.load_plugin_bytes(path)?;
        self.load_plugin(&bytes)
    }

    fn load_plugin_bytes(
        &self,
        path: &std::path::Path,
    ) -> Result<Vec<u8>, fluent_wasm_plugin::runtime::WasmError> {
        self.table
            .lock()
            .unwrap()
            .get(&path.as_os_str().as_encoded_bytes().to_vec())
            .cloned()
            .ok_or_else(|| {
                fluent_wasm_plugin::runtime::WasmError::PluginLoad(format!(
                    "no bytes for {}",
                    path.display()
                ))
            })
    }
}

fn descriptor(name: &str, description: &str) -> fluent_types::ToolDescriptor {
    fluent_types::ToolDescriptor {
        name: name.to_string(),
        description: description.to_string(),
        input_schema: serde_json::json!({"type": "object"}),
        tags: vec!["tools".to_string()],
        version: 1,
    }
}

fn choice(label: &str, confidence: f64) -> Decision {
    Decision::from_distribution(
        label,
        vec![
            (label.to_string(), confidence),
            ("other".to_string(), 1.0 - confidence),
        ],
        "m".into(),
        1,
        5,
        false,
    )
    .expect("canned")
}

fn score(expected_top: &str, top_p: f64) -> Decision {
    let rungs = ["1", "2", "3", "4", "5"];
    let rest = (1.0 - top_p) / (rungs.len() - 1) as f64;
    Decision::from_distribution(
        expected_top,
        rungs
            .iter()
            .map(|r| (r.to_string(), if *r == expected_top { top_p } else { rest }))
            .collect(),
        "m".into(),
        1,
        5,
        false,
    )
    .expect("canned")
}

fn client(script: Vec<Result<Decision, DecisionError>>) -> fluent_llm::client::LlmClient {
    let backend: Arc<dyn DecideBackend> = Arc::new(ScriptedDecideBackend::new(script));
    let mut client = fluent_llm::client::LlmClient::new("http://127.0.0.1:9", "stub");
    client.decider.decide_backend = Some(backend);
    client
}

fn selector(script: Vec<Result<Decision, DecisionError>>) -> SelectToolUnit {
    let mut lib = ToolLibrary::open_in_memory().expect("in-memory");
    lib.register(
        &descriptor("alpha", "alpha processor handles invoices"),
        None,
    )
    .expect("register");
    lib.register(&descriptor("beta", "beta processor handles invoices"), None)
        .expect("register");
    let rt = Arc::new(TableRuntime {
        table: Mutex::new(HashMap::new()),
    });
    SelectToolUnit::new(
        Arc::new(lib),
        HashMap::from([
            ("alpha".to_string(), b"alpha-bytes".to_vec()),
            ("beta".to_string(), b"beta-bytes".to_vec()),
        ]),
        SelectionPolicy::new(FlowAsk::ask(0.5)),
        client(script),
        rt as Arc<dyn fluent_wasm_plugin::runtime::WasmRuntime>,
        fluent_concurrency::tokio_runtime(),
        fluent_wvr::CapabilitySet::new(),
    )
}

fn server_with(script: Vec<Result<Decision, DecisionError>>) -> McpServer {
    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    McpServer::new(db)
        .with_workspace(None, None, Toolset::Full)
        .with_tool_dispatch(selector(script))
}

fn call(server: &McpServer, arguments: serde_json::Value) -> serde_json::Value {
    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "tools/call",
        "id": 1,
        "params": {"name": "guidance_call_tool", "arguments": arguments}
    });
    let raw = serde_json::to_string(&request).expect("request");
    let response = server.handle_request(&raw).expect("handle");
    serde_json::from_str(&response).expect("parse")
}

#[test]
fn dispatch_golden_runs_selected_tool() {
    let server = server_with(vec![
        Ok(choice("beta", 0.9)),
        Ok(score("2", 0.9)),
        Ok(score("5", 0.9)),
    ]);
    let resp = call(&server, serde_json::json!({"query": "invoices"}));
    assert!(resp["error"].is_null(), "golden call must succeed: {resp}");
    let text = resp["result"]["content"][0]["text"].as_str().expect("text");
    assert!(
        text.contains("ran-beta"),
        "must run the selected tool, got: {text}"
    );
    assert_eq!(resp["result"]["selection"]["tool"], "beta");
    assert_eq!(resp["result"]["selection"]["settled"], true);
    assert!(
        !resp["result"]["selection"]["path"]
            .as_array()
            .expect("path")
            .is_empty(),
        "audit path recorded"
    );
}

#[test]
fn unknown_pinned_tool_is_rejected() {
    let server = server_with(vec![]);
    let resp = call(
        &server,
        serde_json::json!({"query": "invoices", "tool": "ghost"}),
    );
    assert_eq!(resp["error"]["code"], -32602);
    assert!(
        resp["error"]["message"]
            .as_str()
            .expect("message")
            .contains("unknown tool"),
        "{resp}"
    );
}

#[test]
fn pinned_tool_runs_despite_unrecallable_query() {
    let server = server_with(vec![]);
    let resp = call(
        &server,
        serde_json::json!({"query": "zzz-no-match", "tool": "alpha"}),
    );
    assert!(resp["error"].is_null(), "pin skips recall: {resp}");
    let text = resp["result"]["content"][0]["text"].as_str().expect("text");
    assert!(text.contains("ran-alpha"), "{text}");
    assert_eq!(resp["result"]["selection"]["tool"], "alpha");
    assert_eq!(resp["result"]["selection"]["settled"], true);
}

#[test]
fn unsettled_selection_falls_back_to_recall_order() {
    let server = server_with(vec![Err(DecisionError::Unavailable("down".to_string()))]);
    let resp = call(&server, serde_json::json!({"query": "invoices"}));
    assert!(resp["error"].is_null(), "fallback succeeds: {resp}");
    let text = resp["result"]["content"][0]["text"].as_str().expect("text");
    assert!(text.contains("ran-alpha"), "{text}");
    assert_eq!(resp["result"]["selection"]["tool"], "alpha");
    assert_eq!(resp["result"]["selection"]["settled"], false);
}

#[test]
fn empty_recall_is_an_error() {
    let server = server_with(vec![]);
    let resp = call(&server, serde_json::json!({"query": "zzz-no-match"}));
    assert_eq!(resp["error"]["code"], -32000, "{resp}");
}

#[test]
fn missing_query_is_rejected() {
    let server = server_with(vec![]);
    let resp = call(&server, serde_json::json!({}));
    assert_eq!(resp["error"]["code"], -32602, "{resp}");
}

#[test]
fn unconfigured_dispatch_fails_closed() {
    let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
    let server = McpServer::new(db).with_workspace(None, None, Toolset::Full);
    let resp = call(&server, serde_json::json!({"query": "invoices"}));
    assert_eq!(resp["error"]["code"], -32000, "{resp}");
    assert!(
        resp["error"]["message"]
            .as_str()
            .expect("message")
            .contains("not configured"),
        "{resp}"
    );
}
