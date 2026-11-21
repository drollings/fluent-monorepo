use std::sync::Arc;

use fluent_llm::client::{is_malformed_response, ChatBackend, LlmClient};
use fluent_llm::LlmConfig;
use fluent_llm::LlmRequestQueue;
use fluent_wvr::prelude::*;
use internment::ArcIntern;

use crate::cache_l1::{CacheTier, RoutingResult};
use crate::cache_router::ParallelRouter;

// ---------------------------------------------------------------------------
// Query extraction helper
// ---------------------------------------------------------------------------

const QUERY_KEY: &str = "query";

fn query_deps() -> Vec<ArcIntern<str>> {
    vec![ArcIntern::from("coral.query")]
}

fn extract_query(ctx: &WorkContext) -> Result<String, WorkError> {
    ctx.metadata
        .get(QUERY_KEY)
        .and_then(|v| match v {
            fluent_wvr::MetadataValue::String(s) => Some(s.clone()),
            _ => None,
        })
        .ok_or_else(|| WorkError::Dependency("missing 'query' in WorkContext.metadata".into()))
}

fn make_output(result: &RoutingResult) -> Result<WorkOutput, WorkError> {
    WorkOutput::typed(result.tier.to_string(), result)
}

fn routing_to_work_result(
    result: Result<RoutingResult, crate::error::CacheError>,
) -> Result<WorkOutput, WorkError> {
    match result {
        Ok(r) => make_output(&r),
        Err(e) => Err(WorkError::execution_display(e.to_string())),
    }
}

// ---------------------------------------------------------------------------
// L2 — WASM workflow tier
// ---------------------------------------------------------------------------

/// ---------------------------------------------------------------------------
/// L2 — WASM workflow tier
/// ---------------------------------------------------------------------------
/// ---------------------------------------------------------------------------
/// L2 — WASM workflow tier (selection-based)
///
/// Behavior change from the pre-M11 first-match tier, stated here: L2 no
/// longer runs the first `query`-capable tool. It recalls candidates from
/// the tool library, settles one winner through the gated
/// descent-plus-rerank selection (both must agree), and dispatches the
/// winner as a single-node `wasm-plugin` workspace. An unsettled selection
/// runs the recall-order first candidate; empty recall errors so the
/// cascade falls through to L3. The winning tool name plus the selection
/// audit path ride in the `RoutingResult`; tier thresholds and the
/// L2→L3→L4→L5 fallback order are unchanged.
pub struct L2WasmUnit {
    selector: wasm_llm_tools::execution::SelectToolUnit,
    depends: Vec<ArcIntern<str>>,
    provides: Vec<ArcIntern<str>>,
}

impl L2WasmUnit {
    pub fn new(selector: wasm_llm_tools::execution::SelectToolUnit) -> Self {
        Self {
            selector,
            depends: query_deps(),
            provides: vec![ArcIntern::from("coral.tier.l2")],
        }
    }
}

impl WorkUnit for L2WasmUnit {
    fn name(&self) -> &str {
        "coral.l2.wasm"
    }
    fn depends(&self) -> &[ArcIntern<str>] {
        &self.depends
    }
    fn provides(&self) -> &[ArcIntern<str>] {
        &self.provides
    }
    fn execute(&self, ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        let query = extract_query(ctx)?;
        let output = self.selector.execute(ctx)?;
        let exec: wasm_llm_tools::execution::SelectedToolOutput = output
            .data_take()
            .map_err(|e| WorkError::execution_display(format!("selected tool output: {e}")))?;
        make_output(&RoutingResult {
            query,
            result: exec.result,
            tier: CacheTier::L2WasmWorkflow,
            selected_tool: Some(exec.tool),
            selection_path: exec.path,
            selection_settled: exec.settled,
        })
    }
}

impl FieldAccess for L2WasmUnit {
    fn set_field(&mut self, _name: &str, _value: &str) -> Result<(), FieldError> {
        Err(FieldError::NotFound(
            "L2WasmUnit has no configurable fields".into(),
        ))
    }
    fn get_field(&self, name: &str) -> Result<String, FieldError> {
        match name {
            "tool" => {
                let doc = self.selector.describe();
                Ok(doc.to_string())
            }
            _ => Err(FieldError::NotFound(format!(
                "L2WasmUnit has no field '{name}'"
            ))),
        }
    }
    fn field_names(&self) -> &'static [&'static str] {
        &["tool"]
    }
}

impl Describable for L2WasmUnit {
    fn describe(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "tool": { "type": "string", "description": "Selected WASM tool name" }
            },
            "required": ["tool"]
        })
    }
}

impl_component!(L2WasmUnit);

// ---------------------------------------------------------------------------
// L3 — Graph traversal / keyword search tier
// ---------------------------------------------------------------------------

/// ---------------------------------------------------------------------------
/// L3 — Graph traversal / keyword search tier
/// ---------------------------------------------------------------------------
pub struct L3GraphUnit {
    pub router: Arc<ParallelRouter>,
    depends: Vec<ArcIntern<str>>,
    provides: Vec<ArcIntern<str>>,
}

impl L3GraphUnit {
    pub fn new(router: Arc<ParallelRouter>) -> Self {
        Self {
            router,
            depends: query_deps(),
            provides: vec![ArcIntern::from("coral.tier.l3")],
        }
    }
}

impl WorkUnit for L3GraphUnit {
    fn name(&self) -> &str {
        "coral.l3.graph"
    }
    fn depends(&self) -> &[ArcIntern<str>] {
        &self.depends
    }
    fn provides(&self) -> &[ArcIntern<str>] {
        &self.provides
    }
    fn execute(&self, ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        let query = extract_query(ctx)?;
        routing_to_work_result(self.router.route(&query))
    }
}

impl_fieldless!(L3GraphUnit);

impl Describable for L3GraphUnit {
    fn describe(&self) -> serde_json::Value {
        let mut doc = describe_work_unit(self.name(), self.depends(), self.provides(), None);
        // Keep the historical `type: object` envelope callers match on.
        doc["type"] = serde_json::json!("object");
        doc
    }
}

impl_component!(L3GraphUnit);

// ---------------------------------------------------------------------------
// L4 — Semantic (embedding-based) search tier
// ---------------------------------------------------------------------------

/// ---------------------------------------------------------------------------
/// L4 — Semantic (embedding-based) search tier
/// ---------------------------------------------------------------------------
pub struct L4SemanticUnit {
    pub router: Arc<ParallelRouter>,
    pub embedder: Arc<dyn fluent_llm::EmbeddingProvider>,
    depends: Vec<ArcIntern<str>>,
    provides: Vec<ArcIntern<str>>,
}

impl L4SemanticUnit {
    pub fn new(
        router: Arc<ParallelRouter>,
        embedder: Arc<dyn fluent_llm::EmbeddingProvider>,
    ) -> Self {
        Self {
            router,
            embedder,
            depends: query_deps(),
            provides: vec![ArcIntern::from("coral.tier.l4")],
        }
    }
}

impl WorkUnit for L4SemanticUnit {
    fn name(&self) -> &str {
        "coral.l4.semantic"
    }
    fn depends(&self) -> &[ArcIntern<str>] {
        &self.depends
    }
    fn provides(&self) -> &[ArcIntern<str>] {
        &self.provides
    }
    fn execute(&self, ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        let query = extract_query(ctx)?;
        let emb = self
            .embedder
            .embed(&query)
            .map_err(|e| WorkError::execution_display(e.to_string()))?;
        if emb.is_empty() {
            return Err(WorkError::execution_display("empty embedding"));
        }
        routing_to_work_result(self.router.route_with_embedding(&query, &emb))
    }
}

impl_fieldless!(L4SemanticUnit);

impl Describable for L4SemanticUnit {
    fn describe(&self) -> serde_json::Value {
        let mut doc = describe_work_unit(self.name(), self.depends(), self.provides(), None);
        // Keep the historical `type: object` envelope callers match on.
        doc["type"] = serde_json::json!("object");
        doc
    }
}

impl_component!(L4SemanticUnit);

// ---------------------------------------------------------------------------
// L5 — Frontier LLM fallback tier
// ---------------------------------------------------------------------------

/// ---------------------------------------------------------------------------
/// L5 — Frontier LLM fallback tier
/// ---------------------------------------------------------------------------
pub struct L5FrontierUnit {
    pub config: LlmConfig,
    pub chat_backend: Option<Box<dyn ChatBackend>>,
    pub queue: Option<Arc<LlmRequestQueue>>,
    depends: Vec<ArcIntern<str>>,
    provides: Vec<ArcIntern<str>>,
}

impl L5FrontierUnit {
    pub fn new(config: LlmConfig) -> Self {
        Self {
            config,
            chat_backend: None,
            queue: None,
            depends: query_deps(),
            provides: vec![ArcIntern::from("coral.tier.l5")],
        }
    }

    pub fn with_chat_backend(config: LlmConfig, backend: Box<dyn ChatBackend>) -> Self {
        Self {
            config,
            chat_backend: Some(backend),
            queue: None,
            depends: query_deps(),
            provides: vec![ArcIntern::from("coral.tier.l5")],
        }
    }

    /// Attach a shared `LlmRequestQueue` (worker pool) so frontier calls flow
    /// through bounded workers instead of unbounded direct HTTP. The queue's
    /// handler is `fluent_llm::llm_queue::default_handler`, which preserves
    /// the `LlmConfig` fields (`timeout`, `think`, `extra_body_params`,
    /// `debug`, `show_prompts`) exactly.
    pub fn with_queue(config: LlmConfig, queue: Arc<LlmRequestQueue>) -> Self {
        Self {
            config,
            chat_backend: None,
            queue: Some(queue),
            depends: query_deps(),
            provides: vec![ArcIntern::from("coral.tier.l5")],
        }
    }
}

impl WorkUnit for L5FrontierUnit {
    fn name(&self) -> &str {
        "coral.l5.frontier"
    }
    fn depends(&self) -> &[ArcIntern<str>] {
        &self.depends
    }
    fn provides(&self) -> &[ArcIntern<str>] {
        &self.provides
    }
    fn execute(&self, ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        let query = extract_query(ctx)?;
        let anonymized = fluent_llm::anonymize::anonymize(&query);
        let messages = vec![
            fluent_llm::ChatMessage {
                role: "system".into(),
                content: "You are a helpful assistant. Answer concisely.".into(),
            },
            fluent_llm::ChatMessage {
                role: "user".into(),
                content: anonymized,
            },
        ];
        let response = if let Some(ref backend) = self.chat_backend {
            backend
                .chat_complete(&messages)
                .map_err(|e| WorkError::execution_display(format!("frontier error: {e}")))?
        } else {
            // When a shared `LlmRequestQueue` is attached, route through its
            // worker pool (bounded concurrency) via the queued `LlmClient`;
            // otherwise call the HTTP transport directly as before.
            let client = match &self.queue {
                Some(q) => LlmClient::with_queue_and_config(Arc::clone(q), self.config.clone()),
                None => LlmClient::with_config(self.config.clone()),
            };
            client
                .chat_complete(&messages)
                .map_err(|e| WorkError::execution_display(format!("frontier error: {e}")))?
        };
        if is_malformed_response(&response) {
            return Err(WorkError::execution_display("malformed response"));
        }
        make_output(&RoutingResult {
            query,
            result: response,
            tier: CacheTier::L5Frontier,
            selected_tool: None,
            selection_path: Vec::new(),
            selection_settled: false,
        })
    }
}

impl_fieldless!(L5FrontierUnit);

impl Describable for L5FrontierUnit {
    fn describe(&self) -> serde_json::Value {
        let mut doc = describe_work_unit(self.name(), self.depends(), self.provides(), None);
        // Keep the historical `type: object` envelope callers match on.
        doc["type"] = serde_json::json!("object");
        doc
    }
}

impl_component!(L5FrontierUnit);

// ---------------------------------------------------------------------------
// TierRegistry — sequential tier cascade
//
// No separate `TierRegistry` trait is needed. Each tier unit implements
// `WorkUnit` (and `Component`), and its `provides()` returns a unique
// identifier (`"coral.tier.l2"`, `"coral.tier.l3"`, etc.) that serves as
// the tier-identification mechanism.  `TierRegistry` is simply a
// `Vec<Arc<dyn Component>>` iterated in registration order — the first
// tier that returns `Ok` wins.  Adding a new tier means implementing
// `WorkUnit` + `Component` and pushing it into the registry; no additional
// trait or dispatch table is needed because `fluent_wvr::Component` +
// `TierRegistry` already provides the registry/execution abstraction.
// ---------------------------------------------------------------------------

/// ---------------------------------------------------------------------------
/// TierRegistry — sequential tier cascade
///
/// No separate `TierRegistry` trait is needed. Each tier unit implements
/// `WorkUnit` (and `Component`), and its `provides()` returns a unique
/// identifier (`"coral.tier.l2"`, `"coral.tier.l3"`, etc.) that serves as
/// the tier-identification mechanism.  `TierRegistry` is simply a
/// `Vec<Arc<dyn Component>>` iterated in registration order — the first
/// tier that returns `Ok` wins.  Adding a new tier means implementing
/// `WorkUnit` + `Component` and pushing it into the registry; no additional
/// trait or dispatch table is needed because `fluent_wvr::Component` +
/// `TierRegistry` already provides the registry/execution abstraction.
/// ---------------------------------------------------------------------------
pub struct TierRegistry {
    cascade: ComponentCascade,
}

impl TierRegistry {
    pub fn new(tiers: Vec<Arc<dyn Component>>) -> Self {
        Self {
            cascade: ComponentCascade::with_units(tiers),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.cascade.is_empty()
    }

    pub fn len(&self) -> usize {
        self.cascade.len()
    }

    pub fn execute(&self, query: &str, depth: u8) -> Result<RoutingResult, WorkError> {
        let mut ctx = WorkContext::default();
        ctx.metadata
            .insert(QUERY_KEY.into(), query.to_string().into());
        if depth > 0 {
            ctx.metadata.insert("depth".into(), i64::from(depth).into());
        }

        if self.cascade.is_empty() {
            return Err(WorkError::execution_display("no tiers configured"));
        }

        // Single deserialize hop via the shared cascade helper: tiers
        // serialize once with `WorkOutput::typed`, this consumes it back.
        self.cascade.execute_typed::<RoutingResult>(&ctx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Library;

    #[test]
    fn test_tier_registry_empty_returns_error() {
        let reg = TierRegistry::new(vec![]);
        assert!(reg.execute("test", 0).is_err());
    }

    #[test]
    fn test_l5_frontier_unit_name() {
        let unit = L5FrontierUnit::new(
            LlmConfig::new()
                .api_url("http://localhost:11434/v1".into())
                .model("llama3".into())
                .build(),
        );
        assert_eq!(unit.name(), "coral.l5.frontier");
        assert_eq!(unit.depends().len(), 1);
        assert_eq!(unit.provides().len(), 1);
        assert!(unit.queue.is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_l5_frontier_unit_with_queue_routes_through_pool() {
        // When a shared `LlmRequestQueue` is attached, frontier calls flow
        // through the worker pool (`default_handler` HTTP transport) instead of
        // unbounded direct HTTP. An unreachable endpoint surfaces an error from
        // the queue, proving the wiring exists end-to-end.
        let queue = fluent_llm::llm_queue::build_default_queue(
            fluent_concurrency::tokio_runtime(),
            &fluent_llm::protocol::LlmQueueConfig {
                worker_count: 2,
                queue_capacity: 20,
            },
        );
        let unit = L5FrontierUnit::with_queue(
            LlmConfig::new()
                .api_url("http://127.0.0.1:1/v1".into())
                .model("test".into())
                .timeout(std::time::Duration::from_millis(100))
                .build(),
            queue,
        );
        assert_eq!(
            unit.queue.as_ref().expect("queue attached").worker_count(),
            2
        );

        let mut ctx = WorkContext::default();
        ctx.metadata.insert("query".into(), "hello".into());
        let output = unit.execute(&ctx);
        assert!(
            output.is_err(),
            "unreachable endpoint must surface an error from the queued path"
        );
    }

    #[test]
    fn test_l3_graph_unit_describe() {
        let lib = Arc::new(Library::open_in_memory().expect("db"));
        let router = Arc::new(ParallelRouter::new(lib, 10, 0.7, 4));
        let unit = L3GraphUnit::new(router);
        let desc = unit.describe();
        assert_eq!(desc["type"], "object");
    }

    #[test]
    fn test_extract_query_missing() {
        let ctx = WorkContext::default();
        assert!(extract_query(&ctx).is_err());
    }

    #[test]
    fn test_extract_query_present() {
        let mut ctx = WorkContext::default();
        ctx.metadata.insert("query".into(), "hello".into());
        assert_eq!(extract_query(&ctx).unwrap(), "hello");
    }

    // --- L2 selection tests (M11) ---
    //
    // Fixture: two query-capable tools sharing the token `invoices`, so one
    // query recalls both in name order `[alpha, beta]`. A scripted decision
    // backend settles on beta; execution must run beta's bytes (not the
    // first tool's) and record the selection path in the result.

    mod l2_selection {
        use super::*;
        use fluent_llm::decision::{
            DecideBackend, Decision, DecisionError, FlowAsk, ScriptedDecideBackend,
        };
        use std::collections::HashMap;
        use std::sync::Arc;
        use wasm_llm_tools::execution::SelectToolUnit;
        use wasm_llm_tools::recall::ToolLibrary;
        use wasm_llm_tools::selection::SelectionPolicy;

        struct TableRuntime {
            table: std::sync::Mutex<HashMap<Vec<u8>, Vec<u8>>>,
        }

        impl crate::wasm_runtime::WasmRuntime for TableRuntime {
            fn load_plugin(
                &self,
                wasm_bytes: &[u8],
            ) -> Result<Box<dyn crate::wasm_runtime::WasmPlugin>, crate::wasm_runtime::WasmError>
            {
                struct Marker(Vec<u8>);
                impl crate::wasm_runtime::WasmPlugin for Marker {
                    fn call(
                        &mut self,
                        _payload: &[u8],
                    ) -> Result<Vec<u8>, crate::wasm_runtime::WasmError> {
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
            ) -> Result<Box<dyn crate::wasm_runtime::WasmPlugin>, crate::wasm_runtime::WasmError>
            {
                self.load_plugin(path.as_os_str().as_encoded_bytes())
            }
        }

        fn descriptor(name: &str, description: &str) -> fluent_types::ToolDescriptor {
            fluent_types::ToolDescriptor {
                name: name.to_string(),
                description: description.to_string(),
                input_schema: serde_json::json!({"type": "object"}),
                tags: vec!["query".to_string()],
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
                table: std::sync::Mutex::new(HashMap::from([
                    (b"alpha-bytes".to_vec(), b"ran-alpha".to_vec()),
                    (b"beta-bytes".to_vec(), b"ran-beta".to_vec()),
                ])),
            });
            SelectToolUnit::new(
                Arc::new(lib),
                HashMap::from([
                    ("alpha".to_string(), b"alpha-bytes".to_vec()),
                    ("beta".to_string(), b"beta-bytes".to_vec()),
                ]),
                SelectionPolicy::new(FlowAsk::ask(0.5)),
                client(script),
                rt as Arc<dyn crate::wasm_runtime::WasmRuntime>,
                fluent_concurrency::tokio_runtime(),
                fluent_wvr::CapabilitySet::new(),
            )
        }

        fn ctx_with_query(query: &str) -> WorkContext {
            let mut ctx = WorkContext::default();
            ctx.metadata
                .insert("query".into(), query.to_string().into());
            ctx
        }

        #[test]
        fn l2_runs_selected_tool_not_first_tool() {
            let unit = L2WasmUnit::new(selector(vec![
                Ok(choice("beta", 0.9)),
                Ok(score("2", 0.9)),
                Ok(score("5", 0.9)),
            ]));
            let output = unit.execute(&ctx_with_query("invoices")).expect("executes");
            let result: RoutingResult = output.data_take().expect("typed");
            assert_eq!(result.tier, CacheTier::L2WasmWorkflow);
            assert!(
                result.result.contains("ran-beta"),
                "must run the selected tool, got: {}",
                result.result
            );
            assert_eq!(result.selected_tool.as_deref(), Some("beta"));
            assert!(!result.selection_path.is_empty(), "path recorded");
            assert!(result.selection_settled);
        }

        #[test]
        fn l2_unsettled_falls_back_to_recall_order() {
            let unit = L2WasmUnit::new(selector(vec![Err(DecisionError::Unavailable(
                "down".to_string(),
            ))]));
            let output = unit.execute(&ctx_with_query("invoices")).expect("fallback");
            let result: RoutingResult = output.data_take().expect("typed");
            assert!(result.result.contains("ran-alpha"), "recall-order fallback");
            assert_eq!(result.selected_tool.as_deref(), Some("alpha"));
            assert!(!result.selection_settled);
        }

        #[test]
        fn l2_no_recall_errors_so_next_tier_runs() {
            let unit = L2WasmUnit::new(selector(vec![]));
            assert!(
                unit.execute(&ctx_with_query("zzz-no-match")).is_err(),
                "no candidates must error for tier fallback"
            );
        }
    }
}
