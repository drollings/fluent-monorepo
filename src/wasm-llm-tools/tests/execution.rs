//! Single-tool execution: recall → gated selection → one-node workspace.
//!
//! Fixture: two descriptors sharing the token `invoices` so one query
//! recalls both; artifacts map names to bytes; the table runtime serves
//! per-bytes markers. Selection is scripted (no endpoints): tool-level
//! Choice plus per-item Scores.

use super::*;
use fluent_llm::client::LlmClient;
use fluent_llm::decision::{
    DecideBackend, Decision, DecisionError, FlowAsk, ScriptedDecideBackend,
};
use fluent_types::ToolDescriptor;
use std::collections::HashMap;
use std::sync::Arc;

fn descriptor(name: &str, description: &str) -> ToolDescriptor {
    ToolDescriptor {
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

fn client(script: Vec<Result<Decision, DecisionError>>) -> LlmClient {
    let backend: Arc<dyn DecideBackend> = Arc::new(ScriptedDecideBackend::new(script));
    let mut client = LlmClient::new("http://127.0.0.1:9", "stub");
    client.decider.decide_backend = Some(backend);
    client
}

/// Table runtime: artifact bytes map to fixed marker outputs.
struct TableRuntime {
    table: std::sync::Mutex<HashMap<Vec<u8>, Vec<u8>>>,
}

impl TableRuntime {
    fn new() -> Self {
        Self {
            table: std::sync::Mutex::new(HashMap::new()),
        }
    }

    fn insert(&self, bytes: &[u8], output: &[u8]) {
        self.table
            .lock()
            .unwrap()
            .insert(bytes.to_vec(), output.to_vec());
    }
}

impl fluent_wasm_plugin::runtime::WasmRuntime for TableRuntime {
    fn load_plugin(
        &self,
        wasm_bytes: &[u8],
    ) -> Result<
        Box<dyn fluent_wasm_plugin::runtime::WasmPlugin>,
        fluent_wasm_plugin::runtime::WasmError,
    > {
        // Echo bytes serve an echo plugin: it returns the payload it
        // receives, pinning that the query reached the plugin as config.
        if wasm_bytes == b"echo-bytes" {
            struct Echo;
            impl fluent_wasm_plugin::runtime::WasmPlugin for Echo {
                fn call(
                    &mut self,
                    payload: &[u8],
                ) -> Result<Vec<u8>, fluent_wasm_plugin::runtime::WasmError> {
                    Ok(payload.to_vec())
                }
            }
            return Ok(Box::new(Echo));
        }
        struct Marker(Vec<u8>);
        impl fluent_wasm_plugin::runtime::WasmPlugin for Marker {
            fn call(
                &mut self,
                _payload: &[u8],
            ) -> Result<Vec<u8>, fluent_wasm_plugin::runtime::WasmError> {
                Ok(self.0.clone())
            }
        }
        let output = self
            .table
            .lock()
            .unwrap()
            .get(wasm_bytes)
            .cloned()
            .unwrap_or_else(|| wasm_bytes.to_vec());
        Ok(Box::new(Marker(output)))
    }

    fn load_plugin_from_file(
        &self,
        path: &std::path::Path,
    ) -> Result<
        Box<dyn fluent_wasm_plugin::runtime::WasmPlugin>,
        fluent_wasm_plugin::runtime::WasmError,
    > {
        self.load_plugin(path.as_os_str().as_encoded_bytes())
    }
}

fn library() -> Arc<ToolLibrary> {
    let mut lib = ToolLibrary::open_in_memory().expect("in-memory");
    lib.register(
        &descriptor("alpha", "alpha processor handles invoices"),
        None,
    )
    .expect("register alpha");
    lib.register(&descriptor("beta", "beta processor handles invoices"), None)
        .expect("register beta");
    Arc::new(lib)
}

fn artifacts() -> HashMap<String, Vec<u8>> {
    HashMap::from([
        ("alpha".to_string(), b"alpha-bytes".to_vec()),
        ("beta".to_string(), b"beta-bytes".to_vec()),
    ])
}

fn unit(script: Vec<Result<Decision, DecisionError>>) -> SelectToolUnit {
    let rt = Arc::new(TableRuntime::new());
    rt.insert(b"alpha-bytes", b"ran-alpha");
    rt.insert(b"beta-bytes", b"ran-beta");
    SelectToolUnit::new(
        library(),
        artifacts(),
        SelectionPolicy::new(FlowAsk::ask(0.5)),
        client(script),
        rt as Arc<dyn fluent_wasm_plugin::runtime::WasmRuntime>,
        fluent_concurrency::tokio_runtime(),
        fluent_wvr::CapabilitySet::new(),
    )
}

fn ctx_with_query(query: &str) -> fluent_wvr::WorkContext {
    let mut ctx = fluent_wvr::WorkContext::default();
    ctx.metadata
        .insert("query".into(), query.to_string().into());
    ctx
}

#[test]
fn recall_returns_both_candidates() {
    // Recall is a set contract: both candidates resolve. Their relative
    // order is the ranker's business, asserted where ranking is pinned.
    let lib = library();
    let hits = lib.recall("invoices", None, 10);
    let mut names: Vec<&str> = hits.iter().map(|h| h.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, vec!["alpha", "beta"]);
}

#[test]
fn descriptor_lookup_returns_registered_tool() {
    let lib = library();
    let desc = lib.descriptor("beta").expect("beta present");
    assert_eq!(desc.name, "beta");
    assert!(desc.description.contains("invoices"));
    assert!(lib.descriptor("missing").is_none());
}

#[test]
fn settled_selection_executes_calibrated_winner() {
    // Tool level settles on beta; rerank confirms beta first
    // (alpha scores 2, beta scores 5).
    let select = unit(vec![
        Ok(choice("beta", 0.9)),
        Ok(score("2", 0.9)),
        Ok(score("5", 0.9)),
    ]);
    let output = select
        .execute(&ctx_with_query("invoices"))
        .expect("executes");
    let exec: SelectedToolOutput = output.data_take().expect("typed");
    assert_eq!(exec.tool, "beta");
    assert!(
        exec.result.contains("ran-beta"),
        "runs the winner, got: {}",
        exec.result
    );
    assert!(exec.settled);
    assert!(!exec.path.is_empty(), "audit path recorded");
}

#[test]
fn unsettled_selection_falls_back_to_recall_order() {
    let select = unit(vec![Err(DecisionError::Unavailable("down".to_string()))]);
    let output = select
        .execute(&ctx_with_query("invoices"))
        .expect("fallback executes");
    let exec: SelectedToolOutput = output.data_take().expect("typed");
    assert_eq!(exec.tool, "alpha", "falls back to recall-order first");
    assert!(exec.result.contains("ran-alpha"));
    assert!(!exec.settled);
    assert!(exec.path.is_empty());
}

#[test]
fn empty_recall_is_an_error_not_a_guess() {
    let select = unit(vec![]);
    assert!(
        select.execute(&ctx_with_query("zzz-no-match")).is_err(),
        "no candidates must error so the tier falls through"
    );
}

#[test]
fn missing_query_is_an_error() {
    let select = unit(vec![]);
    assert!(
        select.execute(&fluent_wvr::WorkContext::default()).is_err(),
        "missing query must error"
    );
}

#[test]
fn query_reaches_plugin_as_config() {
    // Single-candidate short-circuit: no model calls, and the echo
    // plugin proves the query arrived as the unit payload.
    let mut lib = ToolLibrary::open_in_memory().expect("in-memory");
    lib.register(
        &descriptor("echoer", "echo plugin repeats echoquery input"),
        None,
    )
    .expect("register");
    let rt = Arc::new(TableRuntime::new());
    let select = SelectToolUnit::new(
        Arc::new(lib),
        HashMap::from([("echoer".to_string(), b"echo-bytes".to_vec())]),
        SelectionPolicy::new(FlowAsk::ask(0.5)),
        client(vec![]),
        rt as Arc<dyn fluent_wasm_plugin::runtime::WasmRuntime>,
        fluent_concurrency::tokio_runtime(),
        fluent_wvr::CapabilitySet::new(),
    );
    let output = select
        .execute(&ctx_with_query("echoquery hello"))
        .expect("executes");
    let exec: SelectedToolOutput = output.data_take().expect("typed");
    assert_eq!(exec.tool, "echoer");
    assert!(
        exec.result.contains("echoquery hello"),
        "plugin saw the query, got: {}",
        exec.result
    );
    assert!(exec.settled, "single candidate settles without a model");
}

#[test]
fn pinned_dispatch_runs_named_tool_without_recall() {
    let select = unit(vec![]);
    assert!(select.descriptor("ghost").is_none());
    let beta = select.descriptor("beta").expect("registered");
    // A query recalling nothing still runs the pinned tool: pinning
    // skips recall, it never guesses.
    let output = select
        .execute_pinned(&ctx_with_query("zzz-no-match"), &[beta])
        .expect("executes");
    let exec: SelectedToolOutput = output.data_take().expect("typed");
    assert_eq!(exec.tool, "beta");
    assert!(exec.result.contains("ran-beta"));
    assert!(exec.settled);
}

#[test]
fn pinned_dispatch_needs_candidates_and_query() {
    let select = unit(vec![]);
    assert!(
        select
            .execute_pinned(&ctx_with_query("invoices"), &[])
            .is_err()
    );
    assert!(
        select
            .execute_pinned(
                &fluent_wvr::WorkContext::default(),
                &[select.descriptor("beta").expect("registered")]
            )
            .is_err()
    );
}
