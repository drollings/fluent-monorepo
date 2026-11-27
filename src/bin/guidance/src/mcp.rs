//! MCP (Model Context Protocol) server for guidance.
//!
//! JSON-RPC 2.0 over STDIO, exposing guidance's search capabilities
//! as MCP tools for AI coding assistants.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use common_core::jsonrpc::{
    validate_request, JsonRpcError, JsonRpcHandler, JsonRpcRequest, JsonRpcResponse,
};
use common_core::string::truncate_chars;
use guidance_core::query::hybrid::plan_from_query;
use guidance_core::query::planner::QueryPlanner;
use guidance_core::query::recall::SearchMode;
use guidance_core::query::search_db::GuidanceSearchDb;
use guidance_core::search_types::{
    CodeSymbolType, FragmentContent, FragmentSpan, SearchHit, SearchMatchedBy, SearchPlan,
    SearchPlanRoute, SearchPlanRouteMode,
};
use guidance_core::sync_engine::SyncEngine;
use thiserror::Error;

#[derive(Error, Debug)]
pub enum McpError {
    #[error("IO error: {0}")]
    Io(#[from] common_core::error::IoError),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Db(String),
}

impl From<std::io::Error> for McpError {
    fn from(e: std::io::Error) -> Self {
        McpError::Io(common_core::error::IoError(e))
    }
}

pub struct McpServer {
    db: Arc<GuidanceSearchDb>,
    workspace: Option<PathBuf>,
    json_dir: Option<PathBuf>,
    toolset: Toolset,
    /// Separate per-process tool registry + executor. Built by the
    /// operator for this process only — never shared with Coral's L2
    /// selector (the `KnowledgeStore` seam precedent: same shape, own
    /// instance). `None` serves a fail-closed "not configured" error.
    tool_dispatch: Option<wasm_llm_tools::execution::SelectToolUnit>,
    /// Serving node: one workspace + its DB, bound once per process
    /// (backend construction moves here from per-request, so the
    /// provider cache survives across calls; same config, same
    /// results). Rebuilt when the workspace binds.
    node: Arc<crate::adapter::GuidanceNode>,
    /// Federation handle: this node registers here at bind time. The
    /// single-node tool path serves through `node` directly (full
    /// fidelity — evidence never crosses the federation boundary);
    /// the server path starts serving multi-node queries from M9.
    federation: fluent_mcp::server::Server,
}

/// MCP toolset: `agent` is search-only, `full` adds lifecycle/status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Toolset {
    /// Search-only (`guidance_explain`).
    #[default]
    Agent,
    /// Search + status/lifecycle (`guidance_explain`, `guidance_status`).
    Full,
}

impl Toolset {
    /// Parse the `--toolset` flag value.
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "agent" => Ok(Self::Agent),
            "full" => Ok(Self::Full),
            _ => Err(format!("unknown toolset '{value}' (agent|full)")),
        }
    }
}

/// Freshness contract: `eventual` serves the index as-is (background
/// default); `wait_for_fresh` re-checks staleness first and refreshes when
/// `auto_update` is set and the workspace is configured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FreshnessMode {
    /// Serve as-is; report the observed state.
    #[default]
    Eventual,
    /// Re-check (and optionally refresh) before serving.
    WaitForFresh,
}

/// Observed index freshness, rendered as the `freshness:` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freshness {
    /// No stale files observed.
    Fresh,
    /// Stale files observed (served as-is).
    PossiblyStale,
    /// No workspace configured — staleness is unknowable.
    Unknown,
}

impl Freshness {
    fn as_str(self) -> &'static str {
        match self {
            Self::Fresh => "fresh",
            Self::PossiblyStale => "possibly_stale",
            Self::Unknown => "unknown",
        }
    }
}

/// Coverage vocabulary: how the result set was produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Coverage {
    /// Ranked recall sample (fused index search).
    RankedSample,
    /// Exhaustive `rg` sweep (every match returned).
    RgExhaustive,
    /// `rg` sweep cut at the limit (more matches may exist).
    RgTruncated,
}

impl Coverage {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::RankedSample => "ranked_sample",
            Self::RgExhaustive => "rg_exhaustive",
            Self::RgTruncated => "rg_truncated",
        }
    }
}

/// Input bounds (P5 toolset contract).
pub const MAX_QUERY_CHARS: usize = 4000;
pub const MAX_PATH_FILTERS: usize = 128;
pub const MAX_GROUPS: usize = 32;
pub const MAX_LIMIT: usize = 50;

/// Parsed `guidance_explain` arguments.
#[derive(Debug)]
pub struct ExplainParams {
    /// One or more queries (each ≤ [`MAX_QUERY_CHARS`], at most [`MAX_GROUPS`]).
    pub queries: Vec<String>,
    /// Lexical-only route.
    pub fts: bool,
    /// Vector-only route.
    pub vector: bool,
    /// Result limit after clamping to [`MAX_LIMIT`].
    pub limit: usize,
    /// Glob filters.
    pub globs: Vec<String>,
    /// Workspace-relative path filters.
    pub paths: Vec<String>,
    /// File-type filters.
    pub file_types: Vec<String>,
    /// Symbol-type filters (closed 6-set).
    pub symbol_types: Vec<CodeSymbolType>,
    /// Prefer symbol definitions.
    pub prefer_symbol: bool,
    /// Modification-time floor/ceiling (ms epoch).
    pub mtime_after: Option<i64>,
    /// Modification-time ceiling (ms epoch).
    pub mtime_before: Option<i64>,
    /// Freshness contract.
    pub freshness: FreshnessMode,
    /// Refresh stale files before serving (only with `wait_for_fresh`).
    pub auto_update: bool,
    /// Attach depth-1 graph context lines (explicit user intent; off
    /// by default so the response shape is unchanged unless asked).
    pub context: bool,
}

fn arg_str(arguments: &serde_json::Value, name: &str) -> Option<String> {
    arguments
        .get(name)
        .and_then(|value| value.as_str())
        .map(str::to_string)
}

fn arg_bool(arguments: &serde_json::Value, name: &str) -> bool {
    arguments
        .get(name)
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

fn arg_str_list(arguments: &serde_json::Value, name: &str) -> Vec<String> {
    arguments
        .get(name)
        .and_then(|value| value.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Parse and bound `guidance_explain` arguments (pure; no I/O).
pub fn parse_explain_params(arguments: &serde_json::Value) -> Result<ExplainParams, String> {
    let mut queries = arg_str_list(arguments, "queries");
    if let Some(query) = arg_str(arguments, "query") {
        queries.insert(0, query);
    }
    if queries.is_empty() {
        return Err("query is required".to_string());
    }
    if queries.len() > MAX_GROUPS {
        return Err(format!("at most {MAX_GROUPS} queries per call"));
    }
    for query in &queries {
        if query.trim().is_empty() {
            return Err("query is required".to_string());
        }
        if query.len() > MAX_QUERY_CHARS {
            return Err(format!("query exceeds {MAX_QUERY_CHARS} characters"));
        }
    }
    let fts = arg_bool(arguments, "fts");
    let vector = arg_bool(arguments, "vector");
    let fuse = arg_bool(arguments, "fuse");
    if [fts, vector, fuse].iter().filter(|flag| **flag).count() > 1 {
        return Err("only one of fts, vector, fuse may be set".to_string());
    }
    let limit = arguments
        .get("limit")
        .and_then(|value| value.as_u64())
        .unwrap_or(10) as usize;
    let limit = limit.clamp(1, MAX_LIMIT);
    let globs = arg_str_list(arguments, "globs");
    let paths = arg_str_list(arguments, "paths");
    if globs.len() + paths.len() > MAX_PATH_FILTERS {
        return Err(format!("at most {MAX_PATH_FILTERS} path filters per call"));
    }
    let file_types = arg_str_list(arguments, "fileTypes");
    let mut symbol_types = Vec::new();
    for name in arg_str_list(arguments, "symbolTypes") {
        symbol_types.push(parse_mcp_symbol_type(&name)?);
    }
    let prefer_symbol = arg_bool(arguments, "preferSymbol");
    let mtime_after = arguments.get("mtimeAfter").and_then(|value| value.as_i64());
    let mtime_before = arguments
        .get("mtimeBefore")
        .and_then(|value| value.as_i64());
    if mtime_after.is_some_and(|value| value < 0) || mtime_before.is_some_and(|value| value < 0) {
        return Err("mtime filters must be non-negative ms epoch".to_string());
    }
    let freshness = match arg_str(arguments, "freshness").as_deref() {
        None | Some("eventual") => FreshnessMode::Eventual,
        Some("wait_for_fresh") => FreshnessMode::WaitForFresh,
        Some(other) => {
            return Err(format!(
                "unknown freshness '{other}' (eventual|wait_for_fresh)"
            ));
        }
    };
    Ok(ExplainParams {
        queries,
        fts,
        vector,
        limit,
        globs,
        paths,
        file_types,
        symbol_types,
        prefer_symbol,
        mtime_after,
        mtime_before,
        freshness,
        auto_update: arg_bool(arguments, "autoUpdate"),
        context: arg_bool(arguments, "context"),
    })
}

/// Parse an MCP `symbolTypes` entry against the closed 6-set.
pub fn parse_mcp_symbol_type(value: &str) -> Result<CodeSymbolType, String> {
    match value {
        "module" => Ok(CodeSymbolType::Module),
        "class" => Ok(CodeSymbolType::Class),
        "interface" => Ok(CodeSymbolType::Interface),
        "function" => Ok(CodeSymbolType::Function),
        "value" => Ok(CodeSymbolType::Value),
        "alias" => Ok(CodeSymbolType::Alias),
        _ => Err(format!(
            "unknown symbol type '{value}' (module|class|interface|function|value|alias)"
        )),
    }
}

/// Build one recall plan per query (fused by default; single-route with
/// `fts`/`vector`). Pure.
pub fn build_explain_plans(params: &ExplainParams) -> Vec<SearchPlan> {
    params
        .queries
        .iter()
        .map(|query| {
            if params.fts || params.vector {
                SearchPlan {
                    routes: vec![SearchPlanRoute {
                        mode: if params.fts {
                            SearchPlanRouteMode::Fts
                        } else {
                            SearchPlanRouteMode::Vector
                        },
                        query: query.clone(),
                    }],
                    limit: Some(params.limit),
                    trace: false,
                    prefer_symbol: Some(params.prefer_symbol),
                    symbol_types: (!params.symbol_types.is_empty())
                        .then(|| params.symbol_types.clone()),
                    include_paths: (!params.paths.is_empty()).then(|| params.paths.clone()),
                    globs: (!params.globs.is_empty()).then(|| params.globs.clone()),
                    file_types: (!params.file_types.is_empty()).then(|| params.file_types.clone()),
                    modified_after: params.mtime_after,
                    modified_before: params.mtime_before,
                    ..Default::default()
                }
            } else {
                // One planner, one verdict (shared with the CLI fused
                // path): intent and symbol preference derive together;
                // the plan below only translates the verdict into routes.
                // Bare identifiers earn symbol preference without the
                // flag (H-1 parity with the CLI); the flag only
                // re-asserts what Symbol/Graph verdicts already earn.
                let planned = QueryPlanner::plan(query, params.prefer_symbol);
                let mut plan = plan_from_query(query, &planned, params.limit);
                plan.symbol_types =
                    (!params.symbol_types.is_empty()).then(|| params.symbol_types.clone());
                plan.include_paths = (!params.paths.is_empty()).then(|| params.paths.clone());
                plan.globs = (!params.globs.is_empty()).then(|| params.globs.clone());
                plan.file_types =
                    (!params.file_types.is_empty()).then(|| params.file_types.clone());
                plan.modified_after = params.mtime_after;
                plan.modified_before = params.mtime_before;
                plan
            }
        })
        .collect()
}

fn matched_by_name(matched_by: &SearchMatchedBy) -> &'static str {
    guidance_core::query::hybrid::matched_by_name(*matched_by)
}

fn range_suffix(range: &FragmentSpan) -> Option<String> {
    match range {
        FragmentSpan::Text {
            start_line,
            end_line,
            ..
        } => Some(format!("{start_line}-{end_line}")),
        FragmentSpan::File
        | FragmentSpan::Byte { .. }
        | FragmentSpan::Page { .. }
        | FragmentSpan::PageText { .. }
        | FragmentSpan::PageRegion { .. } => None,
    }
}

fn evidence_text(content: &FragmentContent) -> Option<String> {
    match content {
        FragmentContent::Text { text } => {
            let first = text.lines().next().unwrap_or("").trim();
            (!first.is_empty()).then(|| truncate_chars(first, 200))
        }
        FragmentContent::Image { .. } => None,
    }
}

/// Display title for a hit: symbol name, section heading, or entity id.
/// Shared with the CLI explain table (one title rule, two renderers).
#[must_use]
pub fn hit_title(hit: &SearchHit) -> String {
    for evidence in &hit.evidence {
        if let Some(metadata) = &evidence.metadata {
            match metadata {
                guidance_core::search_types::EntityMetadata::Code { symbol_name, .. } => {
                    if let Some(name) = symbol_name {
                        return name.clone();
                    }
                }
                guidance_core::search_types::EntityMetadata::Markdown { heading, .. } => {
                    if let Some(heading) = heading {
                        return heading.clone();
                    }
                }
            }
        }
    }
    hit.entity.id.clone()
}

/// Render fused hits with `path:start-end` ranges, `matched:` lines, and
/// `matchedBy` provenance (pure). Every fused hit carries its `file:line`
/// citation — search-then-verify is taught by the format and enforced by
/// the grounding layer before synthesis.
pub fn render_explain(
    hits: &[SearchHit],
    limit: usize,
    freshness: Freshness,
    coverage: Coverage,
    note: Option<&str>,
) -> String {
    let mut out = format!(
        "freshness: {}\ncoverage: {}\n",
        freshness.as_str(),
        coverage.as_str()
    );
    if let Some(note) = note {
        out.push_str(&format!("note: {note}\n"));
    }
    if hits.is_empty() {
        out.push_str("No results found.\n");
        return out;
    }
    for (index, hit) in hits.iter().take(limit).enumerate() {
        let path = &hit.file.relative_path;
        let location = hit
            .evidence
            .iter()
            .find_map(|evidence| range_suffix(&evidence.range))
            .or_else(|| range_suffix(&hit.entity.range))
            .map_or_else(|| path.clone(), |range| format!("{path}:{range}"));
        out.push_str(&format!(
            "\n## {} — {} (rank {}, score {:.2}, matched_by {})\n",
            location,
            hit_title(hit),
            index + 1,
            hit.score.value(),
            matched_by_name(&hit.matched_by)
        ));
        for evidence in hit.evidence.iter().take(3) {
            if let Some(matched) = evidence_text(&evidence.content) {
                out.push_str(&format!("matched: {matched}\n"));
            }
        }
    }
    out
}

impl McpServer {
    pub fn new(db: Arc<GuidanceSearchDb>) -> Self {
        let node = Arc::new(crate::adapter::GuidanceNode::unscoped(
            db.clone(),
            "guidance",
        ));
        Self {
            db,
            workspace: None,
            json_dir: None,
            toolset: Toolset::Agent,
            tool_dispatch: None,
            node,
            federation: fluent_mcp::server::Server::new(),
        }
    }

    /// Bind the workspace index + toolset (freshness checks, `autoUpdate`).
    pub fn with_workspace(
        mut self,
        workspace: Option<PathBuf>,
        json_dir: Option<PathBuf>,
        toolset: Toolset,
    ) -> Self {
        self.workspace = workspace;
        self.json_dir = json_dir;
        self.toolset = toolset;
        // Rebind the serving node to the workspace and register it
        // for federation. A failed bind keeps the previous node
        // (degraded serve, never a construction crash); a failed
        // registration warns (the tool path serves through the node
        // directly, so serving continues).
        let name = crate::adapter::node_name_for(&self.workspace);
        match crate::adapter::GuidanceNode::bound(self.db.clone(), self.workspace.clone(), &name) {
            Ok(node) => {
                let node = Arc::new(node);
                if let Err(error) =
                    crate::adapter::GuidanceNode::register(self.federation.registry(), node.clone())
                {
                    eprintln!("warning: node registration refused ({error}); serving unregistered");
                }
                self.node = node;
            }
            Err(error) => {
                eprintln!("warning: node bind refused ({error}); serving previous node");
            }
        }
        self
    }

    /// Attach this process's tool registry + executor. Separate instance
    /// from any other process's (Coral L2 owns its own) — registration
    /// here never leaks into another process's recall index. Operator
    /// seam: production wiring lands with registry config; unit tests
    /// are the current callers.
    #[cfg(test)]
    pub fn with_tool_dispatch(
        mut self,
        selector: wasm_llm_tools::execution::SelectToolUnit,
    ) -> Self {
        self.tool_dispatch = Some(selector);
        self
    }

    fn dispatch(&self, request: &JsonRpcRequest) -> JsonRpcResponse {
        match request.method.as_str() {
            "initialize" => self.handle_initialize(request),
            "tools/list" => self.handle_tools_list(request),
            "tools/call" => self.handle_tools_call(request),
            _ => common_core::jsonrpc::method_not_found(request.id.clone(), &request.method),
        }
    }

    fn handle_initialize(&self, request: &JsonRpcRequest) -> JsonRpcResponse {
        JsonRpcResponse {
            jsonrpc: "2.0".into(),
            id: request.id.clone(),
            result: Some(serde_json::json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {
                    "tools": {}
                },
                "serverInfo": {
                    "name": "guidance",
                    "version": "0.1.0"
                }
            })),
            error: None,
        }
    }

    fn handle_tools_list(&self, request: &JsonRpcRequest) -> JsonRpcResponse {
        let mut tools: Vec<serde_json::Value> = vec![serde_json::json!({
            "name": "guidance_explain",
            "description": "Search the codebase knowledge graph for identifiers, functions, modules, and patterns. Returns ranked results with file:line citations, matched lines, and hybrid-route provenance.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Search query (identifier, keyword, or natural language question, max 4000 chars)"
                    },
                    "queries": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Additional queries (max 32 groups per call)"
                    },
                    "fts": {
                        "type": "boolean",
                        "description": "Lexical FTS route only (default fuses all routes)"
                    },
                    "vector": {
                        "type": "boolean",
                        "description": "Vector route only (default fuses all routes)"
                    },
                    "fuse": {
                        "type": "boolean",
                        "description": "Explicit RRF fusion across FTS + vector + lemma routes"
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Maximum number of results (default: 10, max: 50)"
                    },
                    "globs": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Glob filters (at most 128 path filters per call)"
                    },
                    "paths": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Workspace-relative path filters"
                    },
                    "fileTypes": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "File-type filters"
                    },
                    "symbolTypes": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Symbol-type filters (module|class|interface|function|value|alias)"
                    },
                    "preferSymbol": {
                        "type": "boolean",
                        "description": "Prefer symbol definitions over prose matches"
                    },
                    "mtimeAfter": {
                        "type": "integer",
                        "description": "Modification-time floor (ms epoch)"
                    },
                    "mtimeBefore": {
                        "type": "integer",
                        "description": "Modification-time ceiling (ms epoch)"
                    },
                    "freshness": {
                        "type": "string",
                        "description": "eventual (serve as-is, default) or wait_for_fresh"
                    },
                    "autoUpdate": {
                        "type": "boolean",
                        "description": "Refresh stale files before serving (with wait_for_fresh)"
                    },
                    "context": {
                        "type": "boolean",
                        "description": "Include depth-1 graph context lines (provenance, same format as the explain output) as a separate context array beside the hits (default: false)"
                    }
                },
                "required": ["query"]
            }
        })];
        if self.toolset == Toolset::Full {
            tools.push(serde_json::json!({
                "name": "guidance_status",
                "description": "Get the status of the guidance database (node count, embedding count).",
                "inputSchema": {
                    "type": "object",
                    "properties": {}
                }
            }));
            tools.push(serde_json::json!({
                "name": "guidance_call_tool",
                "description": "Select and run a registered WASM tool for the query. Selection is calibrated (decision descent and rerank must agree); disagreement falls back to recall order. Returns the tool result plus the selection audit.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "query": {
                            "type": "string",
                            "description": "What the tool should do (max 4000 chars)"
                        },
                        "tool": {
                            "type": "string",
                            "description": "Optional: pin a registered tool by name, skipping recall. Unknown names are rejected."
                        }
                    },
                    "required": ["query"]
                }
            }));
        }

        JsonRpcResponse {
            jsonrpc: "2.0".into(),
            id: request.id.clone(),
            result: Some(serde_json::json!({ "tools": tools })),
            error: None,
        }
    }

    fn handle_tools_call(&self, request: &JsonRpcRequest) -> JsonRpcResponse {
        let tool_name = request
            .params
            .as_ref()
            .and_then(|p| p.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("");

        let arguments = request
            .params
            .as_ref()
            .and_then(|p| p.get("arguments"))
            .cloned()
            .unwrap_or(serde_json::json!({}));

        match tool_name {
            "guidance_explain" => self.handle_guidance_explain(request, &arguments),
            "guidance_status" if self.toolset == Toolset::Full => {
                self.handle_guidance_status(request)
            }
            "guidance_call_tool" if self.toolset == Toolset::Full => {
                self.handle_guidance_call_tool(request, &arguments)
            }
            _ => JsonRpcResponse {
                jsonrpc: "2.0".into(),
                id: request.id.clone(),
                error: Some(JsonRpcError {
                    code: -32602,
                    message: format!("unknown tool: {tool_name}"),
                }),
                result: None,
            },
        }
    }

    fn handle_guidance_explain(
        &self,
        request: &JsonRpcRequest,
        arguments: &serde_json::Value,
    ) -> JsonRpcResponse {
        let params = match parse_explain_params(arguments) {
            Ok(params) => params,
            Err(message) => {
                return JsonRpcResponse {
                    jsonrpc: "2.0".into(),
                    id: request.id.clone(),
                    error: Some(JsonRpcError {
                        code: -32602,
                        message,
                    }),
                    result: None,
                };
            }
        };
        let (freshness, note) = self.observe_freshness(&params);
        let plans = build_explain_plans(&params);
        // Surface mode mirrors the CLI flags (fts wins on conflict, as
        // in `build_explain_plans`): the policy mapping below is the
        // shared `RecallPolicy::for_surface`, not a second copy.
        let mode = if params.fts {
            SearchMode::Fts
        } else if params.vector {
            SearchMode::Vector
        } else {
            SearchMode::Fuse
        };
        // One node = this workspace + its DB, bound once per
        // process: the adapter owns recall (plan → policy → core →
        // confinement); the shell keeps parsing, freshness,
        // rendering, and the envelope.
        let node = &self.node;
        // L3 embedder from the workspace project config — the same
        // source the CLI search shell uses. Absence degrades through
        // the existing embedder-absent paths, except explicit
        // `vector:true`, which is a named decline (never a silent
        // lemma fallback), identical in kind to the CLI decline.
        if mode == SearchMode::Vector && !node.has_embedder() {
            return JsonRpcResponse {
                jsonrpc: "2.0".into(),
                id: request.id.clone(),
                error: Some(JsonRpcError {
                    code: -32000,
                    message:
                        "guidance_explain vector:true needs an embedding backend: set models.embed \
                        (e.g. \"llama:embed\") with its provider base_url and embed dims \
                        in .guidance-context.json"
                            .to_string(),
                }),
                result: None,
            };
        }
        // Multi-query merge lives in the adapter (best rank wins per
        // entity id, provenance kept): one recall home, not a second
        // loop beside the core.
        let merged = match node.recall_merged(&plans, mode) {
            Ok(hits) => hits,
            Err(error) => {
                return JsonRpcResponse {
                    jsonrpc: "2.0".into(),
                    id: request.id.clone(),
                    error: Some(JsonRpcError {
                        code: -32000,
                        message: error.to_string(),
                    }),
                    result: None,
                };
            }
        };
        let text = render_explain(
            &merged,
            params.limit,
            freshness,
            Coverage::RankedSample,
            note.as_deref(),
        );
        // Additive machine handoff: intent, route, gaps, and confidence
        // axis over the merged hits. Pure classification plus the shared
        // stage conversion — no model, no storage, no shape change to
        // the text content beside this new field.
        let mut explain_fsm = guidance_core::query::strategy::FsmEngine::new();
        let explain_class = explain_fsm.run(&params.queries.join(" "));
        let explain_route = explain_fsm.route(&explain_class).to_string();
        let explain_stages = guidance_core::query::hybrid::stages_from_hits(&merged);
        let explain_envelope = guidance_core::query::envelope::AnswerEnvelope::from_stages(
            &explain_class,
            &explain_route,
            explain_stages,
        );
        // Optional graph context through the shared context assembly
        // (same builder the CLI explain uses): anchors from the merged
        // hits, provenance lines verbatim, no fabricated hits, no score
        // invention — the renderer above never sees them. Off by
        // default; hydration failure degrades to no lines.
        let mut result = serde_json::json!({
            "content": [{
                "type": "text",
                "text": text
            }]
        });
        result["envelope"] = crate::search::envelope_json(&explain_envelope);
        if params.context {
            let lines = match self.workspace.as_ref() {
                Some(workspace) => crate::search::context_lines_for_hits(
                    &merged,
                    &self.db,
                    &workspace.to_string_lossy(),
                )
                .unwrap_or_default(),
                None => Vec::new(),
            };
            result["context"] = serde_json::json!(lines);
        }
        JsonRpcResponse {
            jsonrpc: "2.0".into(),
            id: request.id.clone(),
            result: Some(result),
            error: None,
        }
    }

    /// Observe index freshness for the `freshness:` header. With
    /// `wait_for_fresh` + `autoUpdate` and a configured workspace, stale
    /// files are refreshed before serving; otherwise the observed state is
    /// reported and stale results are served as-is.
    fn observe_freshness(&self, params: &ExplainParams) -> (Freshness, Option<String>) {
        let (Some(workspace), Some(json_dir)) = (self.workspace.as_ref(), self.json_dir.as_ref())
        else {
            return (
                Freshness::Unknown,
                Some("no workspace configured".to_string()),
            );
        };
        let cfg = guidance_core::config::load_config(workspace).unwrap_or_default();
        // Sidecars mirror their source root: probe each configured root
        // with its own engine, so a workspace-root engine never reads
        // `guidance_dir/src/src/...` while the writer uses `src/...`.
        let src_dirs: Vec<std::path::PathBuf> = if cfg.src_dirs.is_empty() {
            vec![workspace.clone()]
        } else {
            cfg.src_dirs.iter().map(|dir| workspace.join(dir)).collect()
        };
        let mut stale = 0usize;
        for src_dir in &src_dirs {
            if !src_dir.is_dir() {
                continue;
            }
            let engine = SyncEngine::new(json_dir.clone(), src_dir.clone());
            stale += engine
                .status()
                .map(|status| status.stale_files)
                .unwrap_or(0);
        }
        if params.freshness == FreshnessMode::WaitForFresh && stale > 0 && params.auto_update {
            let mut refreshed = true;
            for src_dir in &src_dirs {
                if !src_dir.is_dir() {
                    continue;
                }
                let mut engine = SyncEngine::new(json_dir.clone(), src_dir.clone());
                if engine.gen_scoped(src_dir).is_err() {
                    refreshed = false;
                }
            }
            if refreshed {
                let mut restaled = 0usize;
                for src_dir in &src_dirs {
                    if !src_dir.is_dir() {
                        continue;
                    }
                    let engine = SyncEngine::new(json_dir.clone(), src_dir.clone());
                    restaled += engine
                        .status()
                        .map(|status| status.stale_files)
                        .unwrap_or(0);
                }
                return (
                    if restaled == 0 {
                        Freshness::Fresh
                    } else {
                        Freshness::PossiblyStale
                    },
                    None,
                );
            }
            return (
                Freshness::PossiblyStale,
                Some("refresh failed; served as-is".to_string()),
            );
        }
        (
            if stale == 0 {
                Freshness::Fresh
            } else {
                Freshness::PossiblyStale
            },
            None,
        )
    }

    /// Dispatch `guidance_call_tool`: recall → calibrated selection →
    /// single-node `wasm-plugin` execution through this process's own
    /// registry. Pinned names skip recall (unknown names are rejected);
    /// unsettled selection falls back to recall order; empty recall and
    /// execution failures are JSON-RPC errors so callers never mistake
    /// silence for success.
    fn handle_guidance_call_tool(
        &self,
        request: &JsonRpcRequest,
        arguments: &serde_json::Value,
    ) -> JsonRpcResponse {
        let error = |code: i32, message: String| JsonRpcResponse {
            jsonrpc: "2.0".into(),
            id: request.id.clone(),
            error: Some(JsonRpcError { code, message }),
            result: None,
        };
        let query = match arguments.get("query").and_then(|v| v.as_str()) {
            Some(query) if !query.trim().is_empty() => query.to_string(),
            _ => return error(-32602, "query is required".to_string()),
        };
        if query.len() > MAX_QUERY_CHARS {
            return error(
                -32602,
                format!("query exceeds {MAX_QUERY_CHARS} characters"),
            );
        }
        // Selection and execution live in the adapter (one dispatch
        // home); the shell maps the fault to the envelope.
        let exec = match crate::adapter::execute_tool(
            self.tool_dispatch.as_ref(),
            &query,
            arguments.get("tool").and_then(|v| v.as_str()),
        ) {
            Ok(exec) => exec,
            Err(fault) => return error(fault.code, fault.message),
        };
        JsonRpcResponse {
            jsonrpc: "2.0".into(),
            id: request.id.clone(),
            result: Some(serde_json::json!({
                "content": [{
                    "type": "text",
                    "text": exec.result
                }],
                "selection": {
                    "tool": exec.tool,
                    "settled": exec.settled,
                    "path": exec.path
                }
            })),
            error: None,
        }
    }

    fn handle_guidance_status(&self, request: &JsonRpcRequest) -> JsonRpcResponse {
        // Counters live in the adapter (one counts home); the shell
        // wraps them in the content envelope.
        let counts = self.node.status_counts();
        JsonRpcResponse {
            jsonrpc: "2.0".into(),
            id: request.id.clone(),
            result: Some(serde_json::json!({
                "content": [{
                    "type": "text",
                    "text": counts.to_string()
                }]
            })),
            error: None,
        }
    }
}

impl JsonRpcHandler for McpServer {
    fn handle_request(&self, raw: &str) -> Result<String, JsonRpcError> {
        let request: JsonRpcRequest = serde_json::from_str(raw)?;
        // Strict layer, shared with the federation transport:
        // malformed frames never reach dispatch.
        validate_request(&request)?;
        // Notification verdict: absent ids stay silent (converged
        // with the transport — an answered notification is a wire
        // error, never an echo). An explicit null still echoes.
        if !request.id_present {
            return Ok(String::new());
        }
        let response = self.dispatch(&request);
        Ok(serde_json::to_string(&response)?)
    }
}

/// Serve MCP over STDIO with workspace binding (freshness) and toolset.
pub fn serve_stdio_with_options(
    db_path: &Path,
    workspace: Option<PathBuf>,
    json_dir: Option<PathBuf>,
    toolset: Toolset,
) -> Result<(), McpError> {
    let db = if db_path.exists() {
        GuidanceSearchDb::open(db_path).map_err(|e| McpError::Db(e.to_string()))?
    } else {
        GuidanceSearchDb::open_in_memory().map_err(|e| McpError::Db(e.to_string()))?
    };
    // Long-lived handle: converge the fragment HNSW once at startup so
    // every served query probes the graph (~3ms) instead of the exact
    // scan (~35ms). Break-even is ~5 queries (M9); a session serves
    // far more. Warn-and-continue (stderr keeps the stdio protocol
    // clean): exact fallback covers any failure, and in-memory DBs
    // skip trivially below threshold.
    if let Err(error) = db.ensure_fragment_hnsw_built() {
        eprintln!("warning: fragment HNSW not serving ({error}); exact fallback covers queries");
    }

    let server = McpServer::new(Arc::new(db)).with_workspace(workspace, json_dir, toolset);
    common_core::jsonrpc::serve_stdio(&server).map_err(McpError::Io)
}

#[cfg(test)]
#[path = "../tests/mcp_explain.rs"]
mod explain_tests;

#[cfg(test)]
#[path = "../tests/mcp_tool_call.rs"]
mod tool_call_tests;

#[cfg(test)]
#[path = "../tests/split_m0_truncate.rs"]
mod split_m0_truncate_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn make_server() -> McpServer {
        let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
        McpServer::new(db)
    }

    #[test]
    fn test_method_not_found() {
        let server = make_server();
        let req = r#"{"jsonrpc":"2.0","method":"unknown","id":1}"#;
        let response = server.handle_request(req).expect("handle");
        let resp: JsonRpcResponse = serde_json::from_str(&response).expect("parse");
        assert!(resp.error.is_some());
        assert_eq!(resp.error.unwrap().code, -32601);
    }

    #[test]
    fn malformed_frames_never_reach_tools() {
        // Strict layer, shared with the federation transport: bad
        // versions, methods, and id shapes answer -32700 without
        // dispatching (tool errors are -32602/-32000, unknown methods
        // -32601 — distinct codes prove no dispatch).
        let server = make_server();
        for raw in [
            r#"{"jsonrpc":"1.0","id":1,"method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":1,"method":""}"#,
            r#"{"jsonrpc":"2.0","id":true,"method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":[1],"method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":{},"method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":1.5,"method":"tools/list"}"#,
        ] {
            // Validation failures propagate as errors (rendered with
            // a null id by the serve loop) — never a dispatch, so
            // never a tool-shaped code like -32602/-32000.
            let error = server.handle_request(raw).expect_err("malformed");
            assert_eq!(error.code, -32700, "{raw}");
        }
        // Notifications are silence, never an echo (converged with
        // the transport); explicit null still echoes null.
        let silent = server
            .handle_request(r#"{"jsonrpc":"2.0","method":"tools/list"}"#)
            .expect("handled");
        assert!(silent.is_empty(), "notification must stay silent");
        let answered = server
            .handle_request(r#"{"jsonrpc":"2.0","id":null,"method":"tools/list"}"#)
            .expect("handled");
        let value: serde_json::Value = serde_json::from_str(&answered).expect("json");
        assert!(value["id"].is_null(), "explicit null echoes: {answered}");
        assert!(value["result"].is_object(), "{answered}");
        // The well-formed control still dispatches exactly once.
        let response = server
            .handle_request(r#"{"jsonrpc":"2.0","id":9,"method":"tools/list"}"#)
            .expect("handled");
        let value: serde_json::Value = serde_json::from_str(&response).expect("json");
        assert!(value["result"]["tools"].is_array(), "{value}");
        assert_eq!(value["id"], 9);
    }

    #[test]
    fn test_initialize() {
        let server = make_server();
        let req = r#"{"jsonrpc":"2.0","method":"initialize","id":1,"params":{}}"#;
        let response = server.handle_request(req).expect("handle");
        let resp: serde_json::Value = serde_json::from_str(&response).expect("parse");
        assert_eq!(resp["result"]["serverInfo"]["name"], "guidance");
    }

    #[test]
    fn test_tools_list() {
        let server = make_server();
        let req = r#"{"jsonrpc":"2.0","method":"tools/list","id":1,"params":{}}"#;
        let response = server.handle_request(req).expect("handle");
        let resp: serde_json::Value = serde_json::from_str(&response).expect("parse");
        let tools = resp["result"]["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 1, "agent default is search-only: {tools:?}");
        assert_eq!(tools[0]["name"], "guidance_explain");
    }

    #[test]
    fn test_tools_list_full_adds_status() {
        let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
        let server = McpServer::new(db).with_workspace(None, None, Toolset::Full);
        let req = r#"{"jsonrpc":"2.0","method":"tools/list","id":1,"params":{}}"#;
        let response = server.handle_request(req).expect("handle");
        let resp: serde_json::Value = serde_json::from_str(&response).expect("parse");
        let tools = resp["result"]["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 3, "full adds lifecycle + tool-call: {tools:?}");
        let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        assert!(names.contains(&"guidance_explain"));
        assert!(names.contains(&"guidance_status"));
        assert!(names.contains(&"guidance_call_tool"));
    }

    #[test]
    fn test_tools_list_agent_hides_call_tool() {
        let server = make_server();
        let req = r#"{"jsonrpc":"2.0","method":"tools/list","id":1,"params":{}}"#;
        let response = server.handle_request(req).expect("handle");
        let resp: serde_json::Value = serde_json::from_str(&response).expect("parse");
        let tools = resp["result"]["tools"].as_array().expect("tools array");
        assert!(
            tools.iter().all(|t| t["name"] != "guidance_call_tool"),
            "agent default stays search-only: {tools:?}"
        );
    }

    #[test]
    fn test_guidance_explain_empty_db() {
        let server = make_server();
        let req = r#"{"jsonrpc":"2.0","method":"tools/call","id":1,"params":{"name":"guidance_explain","arguments":{"query":"hello"}}}"#;
        let response = server.handle_request(req).expect("handle");
        let resp: serde_json::Value = serde_json::from_str(&response).expect("parse");
        // Should return empty results, not an error
        assert!(resp["result"].is_object());
    }

    #[test]
    fn test_guidance_status_rejected_under_agent_default() {
        let server = make_server();
        let req = r#"{"jsonrpc":"2.0","method":"tools/call","id":1,"params":{"name":"guidance_status","arguments":{}}}"#;
        let response = server.handle_request(req).expect("handle");
        let resp: serde_json::Value = serde_json::from_str(&response).expect("parse");
        assert!(
            resp["result"].is_null(),
            "agent default rejects status: {resp:?}"
        );
        assert!(resp["error"].is_object());
    }

    #[test]
    fn test_guidance_status_full_toolset() {
        let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
        let server = McpServer::new(db).with_workspace(None, None, Toolset::Full);
        let req = r#"{"jsonrpc":"2.0","method":"tools/call","id":1,"params":{"name":"guidance_status","arguments":{}}}"#;
        let response = server.handle_request(req).expect("handle");
        let resp: serde_json::Value = serde_json::from_str(&response).expect("parse");
        assert!(resp["result"].is_object());
    }

    #[test]
    fn status_counts_derive_from_fragments_not_nodes() {
        use guidance_core::query::search_db::{FileRecord, FragmentRecord};
        // No `nodes` rows at all: counts must come from the
        // fragment index, with the same JSON keys as before.
        let db = Arc::new(GuidanceSearchDb::open_in_memory().expect("db"));
        let file = FileRecord {
            id: "f".to_string(),
            absolute_path: "/repo/lib.rs".to_string(),
            relative_path: "lib.rs".to_string(),
            root_path: "/repo".to_string(),
            size_bytes: 10,
            last_modified_time: 10,
            kind: Some("code".to_string()),
            format: "rust".to_string(),
            content_hash: None,
            index_status: Some("indexed".to_string()),
            fail_count: 0,
            last_error: None,
        };
        let fragment = |id: &str, embedding: Option<Vec<f32>>| FragmentRecord {
            id: id.to_string(),
            group: None,
            file_id: "f".to_string(),
            range_json: "{\"kind\":\"file\"}".to_string(),
            content_kind: "text".to_string(),
            content_text: Some(format!("fn {id}() {{}}")),
            cjk_text: String::new(),
            symbol_type: Some("function".to_string()),
            symbol_name: Some(id.to_string()),
            scope: None,
            signature: Some(format!("fn {id}()")),
            doc: None,
            modifiers: String::new(),
            heading: None,
            heading_level: None,
            embedding,
        };
        db.upsert_fragments(
            &file,
            &[fragment("fa", Some(vec![0.5, -0.5])), fragment("fb", None)],
            &[],
        )
        .expect("upsert");
        assert_eq!(
            db.get_node_count().expect("legacy count"),
            0,
            "fixture uses no legacy rows"
        );
        let server = McpServer::new(db).with_workspace(None, None, Toolset::Full);
        let req = r#"{"jsonrpc":"2.0","method":"tools/call","id":1,"params":{"name":"guidance_status","arguments":{}}}"#;
        let response = server.handle_request(req).expect("handle");
        let resp: serde_json::Value = serde_json::from_str(&response).expect("parse");
        let text = resp["result"]["content"][0]["text"]
            .as_str()
            .expect("text content");
        let payload: serde_json::Value = serde_json::from_str(text).expect("payload");
        assert_eq!(payload["node_count"], 2, "{payload}");
        assert_eq!(payload["embedding_count"], 1, "{payload}");
        assert!(payload.get("hnsw_active").is_some(), "{payload}");
        assert!(payload.get("hnsw_points").is_some(), "{payload}");
    }
}
