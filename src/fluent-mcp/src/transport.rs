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
    is_echoable_id, method_not_found, serve_stdio, validate_jsonrpc_version, validate_request,
    validate_response_parts, JsonRpcError, JsonRpcHandler, JsonRpcRequest, JsonRpcResponse,
    METHOD_NOT_FOUND, PARSE_ERROR,
};
use common_core::jsonrpc::MAX_LINE_BYTES;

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

/// Strict-decode one wire line into a shared request: length first
/// (overlong lines are rejected before parsing — same constant as
/// the shared loop's streaming cap), then version `"2.0"`, non-empty
/// method, and an echoable id. Absent ids flow through as
/// `id_present == false` (the notification marker — `dispatch_raw`
/// answers those with silence, never even a null echo).
pub fn decode_request(line: &str) -> Result<JsonRpcRequest, EnvelopeError> {
    if line.len() > MAX_LINE_BYTES {
        return Err(EnvelopeError::Unparseable("overlong line".to_string()));
    }
    let request: JsonRpcRequest =
        serde_json::from_str(line).map_err(|e| EnvelopeError::Unparseable(e.to_string()))?;
    validate_request(&request).map_err(|e| EnvelopeError::Violation(e.message))?;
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
    validate_jsonrpc_version(&response.jsonrpc)
        .map_err(|e| EnvelopeError::Violation(e.message))?;
    validate_response_parts(&response.result, &response.error)
        .map_err(|e| EnvelopeError::Violation(e.message))?;
    Ok(response)
}

/// Method-table failures: explicit, never a silent overwrite.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DispatcherError {
    /// Method already registered (table construction is startup-owned;
    /// a second registration is a config error, not an update).
    #[error("duplicate method registration: {0}")]
    Duplicate(String),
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

    /// Register one method. A duplicate name fails closed with
    /// `Duplicate` (doctrine match with `SourceRegistry::register`):
    /// table construction is startup-owned, so re-registration is
    /// never a legitimate update — the first handler stands.
    pub fn register<F>(&mut self, method: &str, handler: F) -> Result<(), DispatcherError>
    where
        F: Fn(serde_json::Value) -> serde_json::Value + Send + Sync + 'static,
    {
        if self.handlers.contains_key(method) {
            return Err(DispatcherError::Duplicate(method.to_string()));
        }
        self.handlers.insert(method.to_string(), Arc::new(handler));
        Ok(())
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
    /// `None` as null for direct callers). Presence rides the shared
    /// request type, so this path parses exactly once.
    #[must_use]
    pub fn dispatch_raw(&self, line: &str) -> Option<JsonRpcResponse> {
        match decode_request(line) {
            Ok(request) => {
                if !request.id_present {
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
