#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Transport vectors over the shared envelope: strictness pinned
//! through `decode_request`/`decode_response`/`dispatch_raw` plus the
//! `JsonRpcHandler` round-trip the shared serve loop drives.
//! Included via `#[path]` forwarder in `transport.rs`.

use super::*;
use serde_json::json;

fn raw_request(id: Option<serde_json::Value>, method: &str) -> String {
    // The shared request type parses but never serializes
    // (requests arrive; only responses are built) — raw lines are
    // assembled as JSON, exactly as a client sends them.
    let mut value = json!({"jsonrpc": "2.0", "method": method, "params": {}});
    if let Some(id) = id {
        value["id"] = id;
    }
    serde_json::to_string(&value).expect("encode")
}

#[test]
fn envelope_round_trips_request_and_response() {
    let back = decode_request(&raw_request(Some(json!(1)), "tools/list")).expect("decode");
    assert_eq!(back.id, Some(json!(1)));
    assert_eq!(back.method, "tools/list");
    assert_eq!(back.params, Some(json!({})));
    let wire = serde_json::to_string(&JsonRpcResponse {
        jsonrpc: "2.0".to_string(),
        id: Some(json!(1)),
        result: Some(json!({"tools": []})),
        error: None,
    })
    .expect("encode");
    let back = decode_response(&wire).expect("decode");
    assert_eq!(back.id, Some(json!(1)));
    assert_eq!(back.result, Some(json!({"tools": []})));
}

#[test]
fn envelope_rejects_wrong_version_and_bare_results() {
    assert!(decode_request(r#"{"jsonrpc":"1.0","id":1,"method":"m","params":{}}"#).is_err());
    assert!(decode_request(r#"{"jsonrpc":"2.0","id":1,"method":"","params":{}}"#).is_err());
    assert!(decode_request(r#"{"jsonrpc":"2.0","id":true,"method":"m"}"#).is_err());
    // `result` and `error` together is a protocol violation, never
    // a "richer" response.
    assert!(
        decode_response(
            r#"{"jsonrpc":"2.0","id":1,"result":{},"error":{"code":-32000,"message":"x"}}"#
        )
        .is_err()
    );
    // `neither` is a protocol violation too.
    assert!(decode_response(r#"{"jsonrpc":"2.0","id":1}"#).is_err());
    // Wrong-version responses violate too.
    assert!(decode_response(r#"{"jsonrpc":"1.0","id":1,"result":{}}"#).is_err());
}

#[test]
fn dispatcher_routes_known_methods_and_names_unknown_ones() {
    let mut dispatcher = MethodDispatcher::new();
    dispatcher
        .register("tools/list", |_params| json!({"tools": []}))
        .expect("register");
    let response = dispatcher
        .dispatch(&decode_request(&raw_request(Some(json!(7)), "tools/list")).expect("decode"));
    assert_eq!(response.result, Some(json!({"tools": []})));
    assert!(response.error.is_none());
    assert_eq!(response.id, Some(json!(7)));
    let response = dispatcher
        .dispatch(&decode_request(&raw_request(Some(json!(8)), "nope/missing")).expect("decode"));
    let error = response.error.expect("named error");
    // Stated M15 correction: standard `-32601`, not the in-crate `-32602`.
    assert_eq!(error.code, METHOD_NOT_FOUND);
    assert_eq!(error.code, -32601);
    assert!(error.message.contains("nope/missing"));
    assert!(response.result.is_none());
    // Requests are decoded first: unknown wire bytes never reach a handler.
    let response = dispatcher
        .dispatch_raw("not json")
        .expect("malformed still answers");
    let error = response.error.expect("named error");
    assert_eq!(error.code, PARSE_ERROR);
    assert_eq!(response.id, None);
    // Absent ids are notifications (M16 stated behavior change): the
    // handler runs nowhere and nothing is answered — silence, not
    // even a null echo.
    assert!(
        dispatcher
            .dispatch_raw(r#"{"jsonrpc":"2.0","method":"tools/list"}"#)
            .is_none()
    );
}

/// Malformed-never-dispatched matrix: invalid ids, versions, and
/// methods never reach a registered handler (spawn-counter style —
/// the counter proves zero dispatches). Cases travel from the
/// reviewed gateway; the code is fresh.
#[test]
fn malformed_frames_never_reach_handlers() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let mut dispatcher = MethodDispatcher::new();
    {
        let calls = Arc::clone(&calls);
        dispatcher
            .register("tools/list", move |_params| {
                calls.fetch_add(1, Ordering::SeqCst);
                json!([])
            })
            .expect("register");
    }
    // Each malformed line answers (or stays silent) with zero handler runs.
    let frames = [
        // Bad versions.
        r#"{"jsonrpc":"1.0","id":1,"method":"tools/list"}"#,
        r#"{"jsonrpc":"","id":1,"method":"tools/list"}"#,
        // Bad id shapes (valid echo is numbers/strings only).
        r#"{"jsonrpc":"2.0","id":true,"method":"tools/list"}"#,
        r#"{"jsonrpc":"2.0","id":[1],"method":"tools/list"}"#,
        r#"{"jsonrpc":"2.0","id":{"k":1},"method":"tools/list"}"#,
        r#"{"jsonrpc":"2.0","id":1.5,"method":"tools/list"}"#,
        // Empty method.
        r#"{"jsonrpc":"2.0","id":1,"method":""}"#,
        // Unknown method (named error, never dispatched).
        r#"{"jsonrpc":"2.0","id":1,"method":"nope"}"#,
        // Unparseable.
        "not json at all",
        "{\"jsonrpc\":\"2.0\",",
    ];
    for frame in frames {
        let _ = dispatcher.dispatch_raw(frame);
    }
    // The absent-id notification is silent AND undispatched.
    assert!(
        dispatcher
            .dispatch_raw(r#"{"jsonrpc":"2.0","method":"tools/list"}"#)
            .is_none()
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "a malformed frame dispatched"
    );
    // The well-formed control still dispatches exactly once.
    let response = dispatcher
        .dispatch_raw(&raw_request(Some(json!(9)), "tools/list"))
        .expect("control answers");
    assert_eq!(response.result, Some(json!([])));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

/// Id echo rules: numbers and strings echo verbatim; absent ids are
/// notifications (silence); invalid shapes answer `-32700` with a
/// null id and never dispatch.
#[test]
fn id_shapes_echo_or_silence_or_violate() {
    let mut dispatcher = MethodDispatcher::new();
    dispatcher.register("m", |_| json!(true)).expect("register");
    // Valid shapes echo.
    for id in [json!(1), json!("a"), json!(0)] {
        let response = dispatcher
            .dispatch_raw(&raw_request(Some(id.clone()), "m"))
            .expect("valid id answers");
        assert_eq!(response.result, Some(json!(true)));
        assert_eq!(response.id, Some(id));
    }
    // Null id echoes null (explicit null is an id, not a notification).
    let response = dispatcher
        .dispatch_raw(r#"{"jsonrpc":"2.0","id":null,"method":"m"}"#)
        .expect("null id answers");
    assert_eq!(response.id, None);
    // Invalid shapes violate with a null id.
    for frame in [
        r#"{"jsonrpc":"2.0","id":true,"method":"m"}"#,
        r#"{"jsonrpc":"2.0","id":[],"method":"m"}"#,
        r#"{"jsonrpc":"2.0","id":{},"method":"m"}"#,
    ] {
        let response = dispatcher
            .dispatch_raw(frame)
            .expect("invalid id still answers");
        let error = response.error.expect("named error");
        assert_eq!(error.code, PARSE_ERROR);
        assert_eq!(response.id, None);
    }
}

/// Overlong lines are rejected before parsing (same constant as the
/// shared loop's streaming cap — defense in depth for direct API
/// users; the loop itself drains and skips).
#[test]
fn overlong_lines_rejected_before_parse() {
    let big = "x".repeat(MAX_LINE_BYTES + 1);
    let frame = format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"m\",\"params\":\"{big}\"}}");
    assert!(decode_request(&frame).is_err());
    assert!(decode_response(&frame).is_err());
}

#[test]
fn handler_round_trip_serves_the_shared_loop() {
    // The shared serve loop drives `handle_request` per line: raw in,
    // raw out, strictness intact end to end (this is the converted
    // duplex-loop vector — framing now lives in the shared loop).
    use common_core::jsonrpc::JsonRpcHandler;
    let mut dispatcher = MethodDispatcher::new();
    dispatcher
        .register("tools/list", |_params| json!([]))
        .expect("register");
    let out = dispatcher
        .handle_request(&raw_request(Some(json!(1)), "tools/list"))
        .expect("handled");
    let response = decode_response(&out).expect("decode");
    assert_eq!(response.id, Some(json!(1)));
    assert_eq!(response.result, Some(json!([])));
    assert!(response.error.is_none());
    // Unknown methods answer `-32601` through the same path.
    let out = dispatcher
        .handle_request(&raw_request(Some(json!(2)), "nope"))
        .expect("handled");
    let response = decode_response(&out).expect("decode");
    assert_eq!(response.error.expect("named error").code, -32601);
    // Notifications are silent through the handler too: empty `Ok`,
    // which the shared loop never writes.
    let out = dispatcher
        .handle_request(r#"{"jsonrpc":"2.0","method":"tools/list"}"#)
        .expect("handled");
    assert!(out.is_empty(), "notification must stay silent");
}

#[test]
fn duplicate_registration_fails_closed_first_handler_stands() {
    let mut dispatcher = MethodDispatcher::new();
    dispatcher
        .register("m", |_| json!(1))
        .expect("first registration stands");
    let err = dispatcher
        .register("m", |_| json!(2))
        .expect_err("duplicate must fail closed");
    assert!(
        matches!(err, DispatcherError::Duplicate(_)),
        "fail-closed with a name: {err}"
    );
    // The first handler stands: no silent overwrite.
    let response =
        dispatcher.dispatch(&decode_request(&raw_request(Some(json!(7)), "m")).expect("decode"));
    assert_eq!(response.result, Some(json!(1)));
    assert!(response.error.is_none());
}
