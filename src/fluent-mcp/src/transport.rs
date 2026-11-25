//! Federated JSON-RPC transport: the shared `common_core::jsonrpc`
//! envelope types + serve loop, with this crate's dispatcher and
//! strict validation layer on top. The in-crate envelope is gone
//! (M15 consolidation — one envelope, owned by `common-core`); what
//! stays here is the method table and the strictness the shared
//! types do not check: protocol version, non-empty method, id
//! shapes, and result/error exclusivity.
//!
//! Serving contract: requests run sequentially in arrival order
//! (determinism wins — no parallel serving); a missing id is a
//! notification (M16 stated change: silence, never even a null
//! echo); an overlong line is rejected before parsing (same
//! constant as the shared loop's streaming cap — defense in depth
//! for direct API users). Explicitly out: `ping`/`initialize`/
//! version negotiation (shell protocol, not transport) and any
//! method the table does not name (`-32601`, never a default).
//!
//! Stated deltas from the in-crate envelope (all else byte-identical
//! in behavior): method-not-found `-32602` → standard `-32601`
//! (shared `METHOD_NOT_FOUND`); unknown-method message now reads
//! `method not found: {method}` (shared helper); absent ids are
//! silent instead of echoing `null` (was previously unpinned);
//! error codes are `i32` (shared `JsonRpcError`).

use std::collections::HashMap;
use std::sync::Arc;

pub use common_core::jsonrpc::{
    method_not_found, serve_stdio, JsonRpcError, JsonRpcHandler, JsonRpcRequest, JsonRpcResponse,
    METHOD_NOT_FOUND,
};
use common_core::jsonrpc::MAX_LINE_BYTES;

/// JSON-RPC error code for unparseable frames and protocol
/// violations (version, method, id shape, exclusivity).
pub const PARSE_ERROR: i32 = -32700;

/// Strict-layer failures: unparseable frames and protocol
/// violations. Both render as `PARSE_ERROR` with a null id — the
/// distinction is for operators reading logs, never for clients
/// branching on it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EnvelopeError {
    /// Bytes are not a JSON-RPC request/response at all.
    #[error("unparseable frame: {0}")]
    Unparseable(String),
    /// Right shape, wrong contract (version, method, id, exclusivity).
    #[error("protocol violation: {0}")]
    Violation(String),
}

/// Whether a request id echoes: JSON-RPC ids are strings, numbers,
/// or null. Anything else (bool, array, object) is a violation —
/// never dispatched, never echoed.
fn is_echoable(id: Option<&serde_json::Value>) -> bool {
    match id {
        None => true,
        Some(value) => value.is_null() || value.is_string() || value.is_u64() || value.is_i64(),
    }
}

/// Whether the raw line carries an `id` member at all. Absence is
/// the notification marker; an explicit `"id": null` still counts
/// as present (it echoes `null`). Parsed separately because the
/// shared shape folds both into `None`.
fn id_member_present(line: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(line)
        .ok()
        .and_then(|value| value.get("id").cloned())
        .is_some()
}

/// Strict-decode one wire line into a shared request: length first
/// (overlong lines are rejected before parsing — same constant as
/// the shared loop's streaming cap), then version `"2.0"`, non-empty
/// method, and an echoable id. Absent ids flow through as `None`
/// (the notification marker — `dispatch_raw` answers those with
/// silence, never even a null echo).
pub fn decode_request(line: &str) -> Result<JsonRpcRequest, EnvelopeError> {
    if line.len() > MAX_LINE_BYTES {
        return Err(EnvelopeError::Unparseable("overlong line".to_string()));
    }
    let request: JsonRpcRequest =
        serde_json::from_str(line).map_err(|e| EnvelopeError::Unparseable(e.to_string()))?;
    if request.jsonrpc != "2.0" {
        return Err(EnvelopeError::Violation(format!(
            "bad version {:?}",
            request.jsonrpc
        )));
    }
    if request.method.is_empty() {
        return Err(EnvelopeError::Violation("empty method".to_string()));
    }
    if !is_echoable(request.id.as_ref()) {
        return Err(EnvelopeError::Violation("bad id shape".to_string()));
    }
    Ok(request)
}

/// Strict-decode one wire line into a shared response: length
/// first, then version `"2.0"` and exactly one of `result`/`error` —
/// both or neither is a protocol violation, never a richer response.
pub fn decode_response(line: &str) -> Result<JsonRpcResponse, EnvelopeError> {
    if line.len() > MAX_LINE_BYTES {
        return Err(EnvelopeError::Unparseable("overlong line".to_string()));
    }
    let response: JsonRpcResponse =
        serde_json::from_str(line).map_err(|e| EnvelopeError::Unparseable(e.to_string()))?;
    if response.jsonrpc != "2.0" {
        return Err(EnvelopeError::Violation(format!(
            "bad version {:?}",
            response.jsonrpc
        )));
    }
    match (&response.result, &response.error) {
        (Some(_), Some(_)) | (None, None) => Err(EnvelopeError::Violation(
            "exactly one of result/error is required".to_string(),
        )),
        _ => Ok(response),
    }
}

/// Method table: name → handler. Handlers are pure functions over
/// the params value; transport never interprets domain payloads.
#[derive(Default)]
pub struct MethodDispatcher {
    handlers: HashMap<String, Arc<dyn Fn(serde_json::Value) -> serde_json::Value + Send + Sync>>,
}

impl MethodDispatcher {
    /// Empty table.
    #[must_use]
    pub fn new() -> Self {
        Self {
            handlers: HashMap::new(),
        }
    }

    /// Register one method. Later registrations win (last write is
    /// the table; duplicates are config, not an error here).
    pub fn register<F>(&mut self, method: &str, handler: F)
    where
        F: Fn(serde_json::Value) -> serde_json::Value + Send + Sync + 'static,
    {
        self.handlers.insert(method.to_string(), Arc::new(handler));
    }

    /// Dispatch one validated request. Unknown methods get the shared
    /// named `METHOD_NOT_FOUND` error — never a silent drop. The id
    /// echoes verbatim (`None` serializes as `null`).
    #[must_use]
    pub fn dispatch(&self, request: &JsonRpcRequest) -> JsonRpcResponse {
        match self.handlers.get(&request.method) {
            Some(handler) => {
                let params = request.params.clone().unwrap_or(serde_json::Value::Null);
                JsonRpcResponse {
                    jsonrpc: "2.0".to_string(),
                    id: request.id.clone(),
                    result: Some(handler(params)),
                    error: None,
                }
            }
            None => method_not_found(request.id.clone(), &request.method),
        }
    }

    /// Decode one wire line, then dispatch. Unparseable frames and
    /// protocol violations get `Some(PARSE_ERROR)` with a null id
    /// (there is no id to echo, and no handler ever runs on bad
    /// bytes). A missing `id` member is a notification: `None` —
    /// silence, by the stated M16 change (an explicit `"id": null`
    /// still counts as present and echoes `null`). Silence is a wire
    /// decision, never a dispatch decision (`dispatch` still echoes
    /// `None` as null for direct callers).
    #[must_use]
    pub fn dispatch_raw(&self, line: &str) -> Option<JsonRpcResponse> {
        match decode_request(line) {
            Ok(request) => {
                if request.id.is_none() && !id_member_present(line) {
                    return None;
                }
                Some(self.dispatch(&request))
            }
            Err(_) => Some(JsonRpcResponse {
                jsonrpc: "2.0".to_string(),
                id: None,
                result: None,
                error: Some(JsonRpcError {
                    code: PARSE_ERROR,
                    message: "unparseable frame".to_string(),
                }),
            }),
        }
    }
}

impl JsonRpcHandler for MethodDispatcher {
    /// Raw line in, raw line out: the shared serve loop drives this
    /// per line. `None` (a notification) becomes the empty `Ok` —
    /// the loop's notification channel: it writes nothing.
    /// Serialization of the response cannot fail for JSON values;
    /// the `Err` arm is totality, never a reachable path.
    fn handle_request(&self, raw: &str) -> Result<String, JsonRpcError> {
        match self.dispatch_raw(raw) {
            Some(response) => serde_json::to_string(&response).map_err(|e| JsonRpcError {
                code: -32603,
                message: format!("serialize: {e}"),
            }),
            None => Ok(String::new()),
        }
    }
}

#[cfg(test)]
#[path = "../tests/transport.rs"]
mod tests;
