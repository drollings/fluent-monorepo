use common_core::jsonrpc::*;

#[test]
fn method_not_found_response() {
    let resp = method_not_found(Some(serde_json::json!(1)), "unknown");
    assert_eq!(resp.jsonrpc, "2.0");
    assert_eq!(resp.id, Some(serde_json::json!(1)));
    let err = resp.error.unwrap();
    assert_eq!(err.code, -32601);
    assert!(err.message.contains("unknown"));
}

#[test]
fn response_roundtrip() {
    let resp = JsonRpcResponse {
        jsonrpc: "2.0".into(),
        id: Some(serde_json::json!(42)),
        result: Some(serde_json::json!({"ok": true})),
        error: None,
    };
    let json = serde_json::to_string(&resp).unwrap();
    let parsed: JsonRpcResponse = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.id, Some(serde_json::json!(42)));
    assert!(parsed.result.is_some());
    assert!(parsed.error.is_none());
}

use common_core::jsonrpc::{JsonRpcHandler, LineRead, MAX_LINE_BYTES, read_bounded_line};
use std::io::{BufReader, Cursor};
use std::sync::Mutex;

#[test]
fn bounded_line_read_yields_normal_and_empty_lines() {
    let mut reader = BufReader::new(Cursor::new(b"hello\n\nworld"));
    assert_eq!(
        read_bounded_line(&mut reader, 16).expect("read"),
        LineRead::Line("hello".to_string())
    );
    assert_eq!(
        read_bounded_line(&mut reader, 16).expect("read"),
        LineRead::Line(String::new())
    );
    // Final partial line (no newline) is still yielded, like `lines()`.
    assert_eq!(
        read_bounded_line(&mut reader, 16).expect("read"),
        LineRead::Line("world".to_string())
    );
    assert_eq!(
        read_bounded_line(&mut reader, 16).expect("read"),
        LineRead::Eof
    );
}

#[test]
fn bounded_line_read_skips_overlong_and_resumes() {
    // Cap 16: a 100-byte line is drained whole, serving continues after it.
    let mut input = b"short\n".to_vec();
    input.extend(std::iter::repeat_n(b'x', 100));
    input.extend(b"\nafter\n");
    let mut reader = BufReader::new(Cursor::new(input));
    assert_eq!(
        read_bounded_line(&mut reader, 16).expect("read"),
        LineRead::Line("short".to_string())
    );
    assert_eq!(
        read_bounded_line(&mut reader, 16).expect("read"),
        LineRead::Skipped
    );
    assert_eq!(
        read_bounded_line(&mut reader, 16).expect("read"),
        LineRead::Line("after".to_string())
    );
    assert_eq!(
        read_bounded_line(&mut reader, 16).expect("read"),
        LineRead::Eof
    );
}

#[test]
fn bounded_line_read_tolerates_invalid_utf8() {
    // Lossy, never fatal: a bad line degrades to a parse error
    // downstream instead of killing the server (old `lines()?`
    // propagated the error and exited).
    let mut reader = BufReader::new(Cursor::new(vec![0xff, 0xfe, b'\n']));
    match read_bounded_line(&mut reader, 16).expect("read") {
        LineRead::Line(_) => {}
        other => panic!("expected a lossy line, got {other:?}"),
    }
    assert_eq!(
        read_bounded_line(&mut reader, 16).expect("read"),
        LineRead::Eof
    );
}

/// Stub handler: counts calls, echoes, goes silent on demand, fails on demand.
struct StubHandler {
    calls: Mutex<Vec<String>>,
}

impl StubHandler {
    fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
        }
    }
}

impl JsonRpcHandler for StubHandler {
    fn handle_request(&self, raw: &str) -> Result<String, common_core::jsonrpc::JsonRpcError> {
        self.calls.lock().unwrap().push(raw.to_string());
        if raw.contains("silent") {
            return Ok(String::new());
        }
        if raw.contains("boom") {
            return Err(common_core::jsonrpc::JsonRpcError {
                code: -32603,
                message: "boom".to_string(),
            });
        }
        Ok(format!("ok:{raw}"))
    }
}

fn drive(input: &[u8], cap: usize) -> (Vec<String>, String) {
    let handler = StubHandler::new();
    let mut reader = BufReader::new(Cursor::new(input.to_vec()));
    let mut writer: Vec<u8> = Vec::new();
    common_core::jsonrpc::process_lines(&mut reader, &mut writer, &handler, cap).expect("serve");
    let calls = handler.calls.lock().unwrap().clone();
    (calls, String::from_utf8(writer).expect("utf8 out"))
}

#[test]
fn process_lines_serves_skips_and_keeps_order() {
    let (calls, out) = drive(b"a\n\nb\n", 16);
    // Empty lines never reach the handler; order is sequential.
    assert_eq!(calls, vec!["a".to_string(), "b".to_string()]);
    assert_eq!(out, "ok:a\nok:b\n");
}

#[test]
fn process_lines_skips_overlong_without_dispatch() {
    let mut input = b"first\n".to_vec();
    input.extend(std::iter::repeat_n(b'y', 64));
    input.extend(b"\nsecond\n");
    let (calls, out) = drive(&input, 16);
    assert_eq!(calls, vec!["first".to_string(), "second".to_string()]);
    assert_eq!(out, "ok:first\nok:second\n");
}

#[test]
fn process_lines_writes_nothing_for_silent_handlers() {
    // The notification channel: an empty `Ok` means no response.
    let (calls, out) = drive(b"silent\nloud\n", 16);
    assert_eq!(calls.len(), 2);
    assert_eq!(out, "ok:loud\n");
}

#[test]
fn process_lines_renders_handler_errors_with_null_id() {
    let (calls, out) = drive(b"boom\n", 16);
    assert_eq!(calls, vec!["boom".to_string()]);
    assert!(
        out.contains("-32603") && out.contains("\"id\":null"),
        "{out}"
    );
}

#[test]
fn max_line_bytes_is_a_mib_with_headroom() {
    // Constant-with-revisit: legitimate MCP lines are KBs; the cap is
    // three orders above them and exists only to close the
    // memory-exhaustion vector.
    assert_eq!(MAX_LINE_BYTES, 1 << 20);
}

#[test]
fn request_id_presence_matrix() {
    // Presence-preserving id: absent and explicit null both parse to
    // `id: None` but differ in `id_present`; every echoable shape
    // keeps its exact value for verbatim echo.
    let absent: JsonRpcRequest =
        serde_json::from_str(r#"{"jsonrpc":"2.0","method":"m"}"#).expect("parse");
    assert_eq!(absent.id, None);
    assert!(!absent.id_present, "absent member must not read as present");

    let null: JsonRpcRequest =
        serde_json::from_str(r#"{"jsonrpc":"2.0","id":null,"method":"m"}"#).expect("parse");
    assert_eq!(null.id, None);
    assert!(null.id_present, "explicit null is present (echoes null)");

    for (line, value) in [
        (
            r#"{"jsonrpc":"2.0","id":1,"method":"m"}"#,
            serde_json::json!(1),
        ),
        (
            r#"{"jsonrpc":"2.0","id":"a","method":"m"}"#,
            serde_json::json!("a"),
        ),
        (
            r#"{"jsonrpc":"2.0","id":0,"method":"m"}"#,
            serde_json::json!(0),
        ),
    ] {
        let request: JsonRpcRequest = serde_json::from_str(line).expect("parse");
        assert_eq!(request.id, Some(value), "{line}");
        assert!(request.id_present, "{line}");
    }

    // Non-echoable shapes still parse (validation rejects them, the
    // type never invents a value): presence without a value to echo.
    for line in [
        r#"{"jsonrpc":"2.0","id":true,"method":"m"}"#,
        r#"{"jsonrpc":"2.0","id":[1],"method":"m"}"#,
        r#"{"jsonrpc":"2.0","id":{"k":1},"method":"m"}"#,
        r#"{"jsonrpc":"2.0","id":1.5,"method":"m"}"#,
    ] {
        let request: JsonRpcRequest = serde_json::from_str(line).expect("parse {line}");
        assert!(request.id_present, "{line}");
    }

    // Serialization is byte-identical for echo: the response envelope
    // carries the parsed id verbatim (null stays null, values stay).
    let echo = |id: Option<serde_json::Value>| {
        serde_json::to_string(&JsonRpcResponse {
            jsonrpc: "2.0".to_string(),
            id,
            result: Some(serde_json::json!({})),
            error: None,
        })
        .expect("encode")
    };
    assert!(echo(null.id).contains("\"id\":null"));
    assert!(echo(absent.id).contains("\"id\":null"));
    assert!(echo(Some(serde_json::json!(1))).contains("\"id\":1"));
}
