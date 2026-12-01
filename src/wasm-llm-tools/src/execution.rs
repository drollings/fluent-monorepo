//! Single-tool execution: recall → selection → one-node workspace.
//!
//! `SelectToolUnit` closes the M9/M10 loop into an executable unit: it
//! recalls candidates from the `ToolLibrary`, settles one winner through
//! the `SelectionPolicy` (descent + rerank agreement), and dispatches the
//! winner as a single-node `WasmWorkspace` through the `Executor`.
//! Unsettled selection falls back to recall order (the same fail-open
//! contract as `rerank_items`); empty recall errors so the caller (a tier
//! cascade) falls through instead of guessing. Multi-tool chains are
//! explicitly deferred: the workspace supports them, selection does not
//! emit them yet.

use std::collections::HashMap;
use std::sync::Arc;

use fluent_llm::client::LlmClient;
use fluent_wasm_plugin::executor::Executor;
use fluent_wasm_plugin::graph::WasmWorkspace;
use fluent_wasm_plugin::runtime::WasmRuntime;
use fluent_wvr::prelude::*;

use crate::recall::ToolLibrary;
use crate::selection::SelectionPolicy;

/// The settled-or-fallback outcome of one tool execution. The message on
/// the enclosing `WorkOutput` names the tool; this body carries the audit
/// trail (selection path + whether descent and rerank agreed).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SelectedToolOutput {
    pub tool: String,
    pub result: String,
    pub path: Vec<String>,
    pub settled: bool,
}

/// Recall → select → execute one tool. Owns no model and no store: the
/// `ToolLibrary` (recall index + descriptors), the artifact table (name →
/// plugin bytes), and the `LlmClient` (decision transport) are injected.
/// Host budgets stay host-side: per-node timeouts come from the unit's
/// `default_timeout` inside the `Executor`, never from guest claims.
pub struct SelectToolUnit {
    library: Arc<ToolLibrary>,
    artifacts: HashMap<String, Vec<u8>>,
    policy: SelectionPolicy,
    client: LlmClient,
    wasm_runtime: Arc<dyn WasmRuntime>,
    exec_runtime: Arc<dyn fluent_wvr::WvrRuntime>,
    caps: CapabilitySet,
    recall_k: usize,
    embedder: Option<Arc<dyn vector_search::embed::EmbeddingProvider>>,
}

impl SelectToolUnit {
    pub fn new(
        library: Arc<ToolLibrary>,
        artifacts: HashMap<String, Vec<u8>>,
        policy: SelectionPolicy,
        client: LlmClient,
        wasm_runtime: Arc<dyn WasmRuntime>,
        exec_runtime: Arc<dyn fluent_wvr::WvrRuntime>,
        caps: CapabilitySet,
    ) -> Self {
        Self {
            library,
            artifacts,
            policy,
            client,
            wasm_runtime,
            exec_runtime,
            caps,
            recall_k: fluent_llm::decision::MAX_DECISION_OPTIONS,
            embedder: None,
        }
    }

    #[must_use]
    pub fn with_recall_k(mut self, k: usize) -> Self {
        self.recall_k = k;
        self
    }

    #[must_use]
    pub fn with_embedder(
        mut self,
        embedder: Arc<dyn vector_search::embed::EmbeddingProvider>,
    ) -> Self {
        self.embedder = Some(embedder);
        self
    }

    /// Look up one registered descriptor by name. Used for pinned
    /// dispatch (`None` means unknown tool, never a guess).
    pub fn descriptor(&self, name: &str) -> Option<fluent_types::ToolDescriptor> {
        self.library.descriptor(name)
    }

    fn query_of(ctx: &WorkContext) -> Result<String, WorkError> {
        ctx.metadata
            .get("query")
            .and_then(|v| match v {
                MetadataValue::String(s) => Some(s.clone()),
                _ => None,
            })
            .ok_or_else(|| WorkError::Dependency("missing 'query' in WorkContext.metadata".into()))
    }

    /// Execute with explicit candidates, skipping recall. Pinned dispatch
    /// passes looked-up descriptors (unknown names never reach here —
    /// the caller rejects them first).
    pub fn execute_pinned(
        &self,
        ctx: &WorkContext,
        candidates: &[fluent_types::ToolDescriptor],
    ) -> Result<WorkOutput, WorkError> {
        if candidates.is_empty() {
            return Err(WorkError::Dependency("no candidate tools pinned".into()));
        }
        self.run(&Self::query_of(ctx)?, candidates)
    }

    fn run(
        &self,
        query: &str,
        candidates: &[fluent_types::ToolDescriptor],
    ) -> Result<WorkOutput, WorkError> {
        // Agreement-gated selection; `None` falls back to recall order
        // (first candidate), never to a guess.
        let (winner, path, settled) =
            match fluent_llm::client::block_on(self.policy.select(&self.client, query, candidates))
            {
                Some(selection) => {
                    let path = selection
                        .path
                        .iter()
                        .map(|(level, label)| format!("L{level}:{label}"))
                        .collect();
                    (selection.descriptor, path, true)
                }
                None => (candidates[0].clone(), Vec::new(), false),
            };
        // Winner first, then recall order sans winner: the first entry
        // with staged bytes runs, so a missing artifact degrades to the
        // next candidate instead of failing the tier.
        let mut ordered = Vec::with_capacity(candidates.len());
        ordered.push(winner);
        for candidate in candidates {
            if ordered.iter().all(|d| d.name != candidate.name) {
                ordered.push(candidate.clone());
            }
        }
        let chosen = ordered
            .iter()
            .find(|d| self.artifacts.contains_key(&d.name))
            .ok_or_else(|| {
                WorkError::execution_display("no recalled tool has staged bytes".to_string())
            })?
            .clone();
        let chosen_name = chosen.name.clone();
        let bytes = self.artifacts.get(&chosen_name).expect("staged");
        let mut workspace = WasmWorkspace::new(Arc::clone(&self.wasm_runtime));
        workspace
            .add_unit(&chosen_name, bytes, &[])
            .map_err(|e| WorkError::execution_display(e.to_string()))?;
        // The query travels as unit config (the `WasmWorkUnit` payload
        // convention): plugins that ignore it behave as before, plugins
        // that read `query` answer the request. Staged before
        // snapshotting so the frozen wave carries it.
        if let Some(unit) = workspace.get(&chosen_name) {
            unit.set_config_shared(HashMap::from([("query".to_string(), query.to_string())]));
        }
        let snapshot = workspace
            .dispatch_snapshot()
            .map_err(|e| WorkError::execution_display(e.to_string()))?;
        let executor = Executor::new(Arc::clone(&self.exec_runtime), self.caps.clone());
        let report = fluent_llm::client::block_on(executor.execute(&workspace, &snapshot));
        let outcome = report.outcomes.into_iter().next().ok_or_else(|| {
            WorkError::execution_display("workspace executed no nodes".to_string())
        })?;
        let output = outcome
            .output
            .map_err(|e| WorkError::execution_display(format!("tool {chosen_name} failed: {e}")))?;
        let result = match &output.data {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Null => output.message.clone(),
            other => other.to_string(),
        };
        // A fallback winner reuses recall order, so the audit path stays
        // empty while `settled` distinguishes it from a single-candidate
        // settlement (which also has an empty path but settled=true).
        let (path, settled) = if chosen_name == ordered[0].name {
            (path, settled)
        } else {
            (Vec::new(), false)
        };
        WorkOutput::typed(
            format!("selected tool {chosen_name}"),
            &SelectedToolOutput {
                tool: chosen_name,
                result,
                path,
                settled,
            },
        )
    }
}

impl WvrWorkUnit for SelectToolUnit {
    fn name(&self) -> &str {
        "wasm_tools.select_tool"
    }
    fn depends(&self) -> &[ArcIntern<str>] {
        &[]
    }
    fn provides(&self) -> &[ArcIntern<str>] {
        &[]
    }
    fn execute(&self, ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        let query = Self::query_of(ctx)?;
        // Optional semantic arm: an embedder failure degrades to
        // keyword-only recall, never to an execution error.
        let query_embedding = self
            .embedder
            .as_ref()
            .and_then(|e| e.embed(&query).ok())
            .filter(|v| !v.is_empty());
        let hits = self
            .library
            .recall(&query, query_embedding.as_deref(), self.recall_k.max(1));
        if hits.is_empty() {
            return Err(WorkError::Dependency(format!(
                "no tools recalled for query {query:?}"
            )));
        }
        let mut candidates = Vec::with_capacity(hits.len());
        for hit in &hits {
            if let Some(desc) = self.library.descriptor(&hit.name) {
                candidates.push(desc);
            }
        }
        if candidates.is_empty() {
            return Err(WorkError::Dependency(
                "recall hits resolve to no descriptors".into(),
            ));
        }
        self.run(&query, &candidates)
    }
}

impl_wvr_fieldless!(SelectToolUnit);

impl WvrDescribable for SelectToolUnit {
    fn describe(&self) -> serde_json::Value {
        let mut doc = describe_wvr_work_unit(self.name(), self.depends(), self.provides(), None);
        doc["type"] = serde_json::json!("object");
        doc
    }
}

impl_wvr_component!(SelectToolUnit);

#[cfg(test)]
#[path = "../tests/execution.rs"]
mod tests;
