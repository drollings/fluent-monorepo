//! Shared JSON-RPC 2.0 types and STDIO transport.
//!
//! Deduplicates `JsonRpcRequest`, `JsonRpcResponse`, `JsonRpcError`, and the
//! line-delimited STDIO read/write loop that was previously copy-pasted in
//! `bin/guidance/src/mcp.rs` and `coral/src/mcp.rs`.

use std::io::{self, BufRead, Write};

use serde::{Deserialize, Serialize};

use crate::error::IoError;

/// JSON-RPC 2.0 request object.
#[derive(Debug, Deserialize)]
pub struct JsonRpcRequest {
    #[allow(dead_code)]
    pub jsonrpc: String,
    pub method: String,
    pub id: Option<serde_json::Value>,
    pub params: Option<serde_json::Value>,
}

/// JSON-RPC 2.0 response object.
#[derive(Debug, Serialize, Deserialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: String,
    pub id: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

/// JSON-RPC 2.0 error object.
#[derive(Debug, Serialize, Deserialize)]
pub struct JsonRpcError {
    pub code: i32,
    pub message: String,
}

impl From<serde_json::Error> for JsonRpcError {
    fn from(e: serde_json::Error) -> Self {
        JsonRpcError {
            code: -32700,
            message: format!("parse error: {e}"),
        }
    }
}

/// Maximum line length on the wire (1 MiB, constant-with-revisit:
/// legitimate MCP lines are KBs — three orders of headroom — while
/// an unbounded `read_line` is a memory-exhaustion vector. Revisit
/// trigger: legitimate traffic approaching the cap needs a framing
/// upgrade, not a bigger number).
pub const MAX_LINE_BYTES: usize = 1 << 20;

/// Outcome of one bounded line read.
#[derive(Debug, PartialEq, Eq)]
pub enum LineRead {
    /// A complete line within cap (newline stripped; may be empty).
    Line(String),
    /// Clean EOF (no bytes pending).
    Eof,
    /// Overlong line: the remainder was drained so the next read
    /// starts clean; the caller skips it without dispatching.
    Skipped,
}

/// Read one line bounded by `cap` content bytes (newline excluded):
/// a complete line, clean EOF, or a drained-and-skipped overlong
/// line. Invalid UTF-8 degrades lossy (a downstream parse error),
/// never a fatal server exit.
pub fn read_bounded_line(
    reader: &mut impl BufRead,
    cap: usize,
) -> Result<LineRead, IoError> {
    let mut content: Vec<u8> = Vec::new();
    let mut overlong = false;
    loop {
        // Copy the window out before consuming: `fill_buf`'s borrow
        // cannot overlap `consume`.
        enum Step {
            Eof,
            NewlineAt(usize),
            Bytes(Vec<u8>),
        }
        let step = {
            let chunk = reader.fill_buf()?;
            if chunk.is_empty() {
                Step::Eof
            } else if overlong {
                match chunk.iter().position(|&b| b == b'\n') {
                    Some(pos) => Step::NewlineAt(pos),
                    None => Step::Bytes(Vec::new()),
                }
            } else {
                // Invariant: `content.len() <= cap`, so `room >= 1` and
                // every iteration consumes at least one byte.
                let room = cap + 1 - content.len();
                let window = &chunk[..chunk.len().min(room)];
                match window.iter().position(|&b| b == b'\n') {
                    Some(pos) => Step::NewlineAt(pos),
                    None => Step::Bytes(window.to_vec()),
                }
            }
        };
        match step {
            Step::Eof => {
                if overlong {
                    return Ok(LineRead::Skipped);
                }
                if content.is_empty() {
                    return Ok(LineRead::Eof);
                }
                return Ok(LineRead::Line(String::from_utf8_lossy(&content).into_owned()));
            }
            Step::NewlineAt(pos) => {
                if overlong {
                    reader.consume(pos + 1);
                    return Ok(LineRead::Skipped);
                }
                content.extend_from_slice(&{
                    let chunk = reader.fill_buf()?;
                    chunk[..pos].to_vec()
                });
                reader.consume(pos + 1);
                return Ok(LineRead::Line(String::from_utf8_lossy(&content).into_owned()));
            }
            Step::Bytes(bytes) => {
                if overlong {
                    // Drain the overlong tail without storing it.
                    let chunk = reader.fill_buf()?;
                    let n = chunk.len();
                    reader.consume(n);
                    continue;
                }
                let n = bytes.len();
                content.extend_from_slice(&bytes);
                reader.consume(n);
                if content.len() > cap {
                    overlong = true;
                    content.clear();
                }
            }
        }
    }
}

/// Drive a line-delimited JSON-RPC 2.0 session over any buffered
/// streams: the hermetic core behind [`serve_stdio`]. Each line is
/// independent — no cross-request state, so ordering is sequential
/// and deterministic. Overlong lines are drained and skipped
/// (never dispatched, never answered); empty lines are skipped;
/// an empty `Ok` response is the notification channel (nothing is
/// written); handler errors render with a null id.
pub fn process_lines<H: JsonRpcHandler>(
    reader: &mut impl BufRead,
    writer: &mut impl Write,
    handler: &H,
    cap: usize,
) -> Result<(), IoError> {
    loop {
        match read_bounded_line(reader, cap)? {
            LineRead::Eof => return Ok(()),
            LineRead::Skipped => {}
            LineRead::Line(line) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                match handler.handle_request(trimmed) {
                    Ok(response) => {
                        if !response.is_empty() {
                            writeln!(writer, "{response}")?;
                            writer.flush()?;
                        }
                    }
                    // Parse/deserialization errors — write a JSON-RPC error response
                    // so the client gets something structured instead of silence.
                    Err(e) => {
                        let resp = JsonRpcResponse {
                            jsonrpc: "2.0".into(),
                            id: None,
                            result: None,
                            error: Some(e),
                        };
                        let json = serde_json::to_string(&resp).map_err(|_| {
                            io::Error::new(io::ErrorKind::InvalidData, "failed to serialize error")
                        })?;
                        writeln!(writer, "{json}")?;
                        writer.flush()?;
                    }
                }
            }
        }
    }
}

/// Standard JSON-RPC "method not found" error code.
pub const METHOD_NOT_FOUND: i32 = -32601;

/// Build a JSON-RPC error response for a method-not-found condition.
pub fn method_not_found(id: Option<serde_json::Value>, method: &str) -> JsonRpcResponse {
    JsonRpcResponse {
        jsonrpc: "2.0".into(),
        id,
        result: None,
        error: Some(JsonRpcError {
            code: METHOD_NOT_FOUND,
            message: format!("method not found: {method}"),
        }),
    }
}

/// Trait for handling JSON-RPC requests.
///
/// Implementors define per-method dispatch. The `serve_stdio` function drives
/// the line-delimited STDIO loop and calls `handle_request` for each incoming
/// JSON object.
///
/// # Examples
///
/// ```no_run
/// use common_core::jsonrpc::{JsonRpcHandler, JsonRpcRequest, JsonRpcResponse, JsonRpcError};
///
/// struct EchoHandler;
///
/// impl JsonRpcHandler for EchoHandler {
///     fn handle_request(&self, raw: &str) -> Result<String, JsonRpcError> {
///         let req: JsonRpcRequest = serde_json::from_str(raw)
///             .map_err(|e| JsonRpcError { code: -32700, message: format!("parse: {e}") })?;
///         let resp = JsonRpcResponse {
///             jsonrpc: "2.0".into(),
///             id: req.id,
///             result: Some(serde_json::json!({ "echo": req.params })),
///             error: None,
///         };
///         serde_json::to_string(&resp)
///             .map_err(|e| JsonRpcError { code: -32603, message: format!("serialize: {e}") })
///     }
/// }
/// ```
pub trait JsonRpcHandler: Send + Sync {
    /// Process a raw JSON-RPC request and return a serialized response.
    fn handle_request(&self, raw: &str) -> Result<String, JsonRpcError>;
}

/// Drive a line-delimited JSON-RPC 2.0 server over STDIO.
///
/// Thin stdin/stdout shell over [`process_lines`] (which owns the
/// line discipline: caps, skip-and-continue, empty-line and
/// notification skipping). Returns when stdin is closed.
///
/// # Examples
///
/// ```no_run
/// use common_core::jsonrpc::{serve_stdio, JsonRpcHandler, JsonRpcError,
///     JsonRpcRequest, JsonRpcResponse, method_not_found};
///
/// struct MyHandler;
/// impl JsonRpcHandler for MyHandler {
///     fn handle_request(&self, raw: &str) -> Result<String, JsonRpcError> {
///         let req: JsonRpcRequest = serde_json::from_str(raw)
///             .map_err(|e| JsonRpcError { code: -32700, message: format!("parse: {e}") })?;
///         match req.method.as_str() {
///             "ping" => {
///                 let resp = JsonRpcResponse {
///                     jsonrpc: "2.0".into(), id: req.id,
///                     result: Some(serde_json::json!("pong")), error: None,
///                 };
///                 Ok(serde_json::to_string(&resp).unwrap())
///             }
///             _ => Ok(serde_json::to_string(&method_not_found(req.id, &req.method)).unwrap()),
///         }
///     }
/// }
///
/// serve_stdio(&MyHandler).unwrap();
/// ```
pub fn serve_stdio<H: JsonRpcHandler>(handler: &H) -> Result<(), IoError> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut stdin = stdin.lock();
    let mut stdout = stdout.lock();
    process_lines(&mut stdin, &mut stdout, handler, MAX_LINE_BYTES)
}
