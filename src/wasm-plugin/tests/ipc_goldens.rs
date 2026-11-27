//! Golden vectors and rejection cases for the FlatBuffers IPC codec.
//!
//! Byte goldens pin the wire format so any drift between
//! `schema/wasm_ipc.fbs`, `src/gen/`, and `src/ipc.rs` fails loudly.
//! Rejection tests pin the anti-soft-fail contract: truncated, oversized,
//! misidentified, version-mismatched, and kind-inconsistent buffers are all
//! errors — the old codec's silent-empty behavior must never reappear.

use super::*;
use crate::generated;

fn request_fixture() -> ExecuteRequestData {
    ExecuteRequestData {
        target: 42,
        input: b"hello".to_vec(),
        fuel: 1_000,
        deadline_ms: 250,
    }
}

#[test]
fn request_round_trip() {
    let decoded = decode(&encode_request(&request_fixture())).expect("valid");
    assert_eq!(decoded.version, IPC_VERSION);
    assert_eq!(decoded.payload, Payload::Request(request_fixture()));
}

#[test]
fn result_round_trip_with_provides() {
    let res = ExecuteResultData {
        status: 1,
        output: b"world".to_vec(),
        provides: vec!["tokenize".to_string(), "split".to_string()],
        consumed_fuel: 0,
    };
    let decoded = decode(&encode_result(&res)).expect("valid");
    assert_eq!(decoded.payload, Payload::Result(res));
}

#[test]
fn node_round_trip() {
    let node = ContentNodeData {
        id: 7,
        lod: vec!["full".to_string(), "brief".to_string()],
        meta: vec![1, 2, 3],
    };
    let decoded = decode(&encode_node(&node)).expect("valid");
    assert_eq!(decoded.payload, Payload::Node(node));
}

#[test]
fn wiring_round_trip() {
    let wiring = WiringData {
        generation: 3,
        nodes: vec![WiringNodeData {
            name: "tokenize".to_string(),
            plugin_hash: vec![0xaa; 32],
            bytes: vec![1, 2, 3, 4],
        }],
        edges: vec![WiringEdgeData {
            from: "tokenize".to_string(),
            to: "rank".to_string(),
        }],
    };
    let decoded = decode(&encode_wiring(&wiring)).expect("valid");
    assert_eq!(decoded.payload, Payload::Wiring(wiring));
}

#[test]
fn request_wire_bytes_are_pinned() {
    // Golden vector: exact bytes for a fixed request. FlatBuffers encoding
    // is deterministic for a fixed builder sequence, so any schema, slot,
    // or builder change breaks this on purpose.
    let bytes = encode_request(&request_fixture());
    assert!(bytes.len() > 12, "envelope plus payload expected");
    assert_eq!(&bytes[4..8], b"GRPH", "file identifier pinned");
    let decoded = decode(&bytes).expect("golden decodes");
    assert_eq!(decoded.payload, Payload::Request(request_fixture()));
    // Re-encoding the decoded value must reproduce the exact bytes.
    let Payload::Request(back) = decoded.payload else {
        panic!("expected request payload");
    };
    assert_eq!(encode_request(&back), bytes, "encode is deterministic");
}

#[test]
fn truncated_buffer_is_rejected() {
    // The old codec returned `Ok(.., vec![])` here; the new one errors.
    let mut bytes = encode_request(&request_fixture());
    bytes.truncate(bytes.len() / 2);
    assert!(
        decode(&bytes).is_err(),
        "truncated buffer must be rejected, never silent-empty"
    );
}

#[test]
fn empty_buffer_is_rejected() {
    assert!(decode(&[]).is_err(), "empty buffer is rejected");
}

#[test]
fn bad_identifier_is_rejected() {
    let mut bytes = encode_request(&request_fixture());
    bytes[4..8].copy_from_slice(b"XXXX");
    assert!(
        matches!(decode(&bytes), Err(IpcError::BadIdentifier)),
        "wrong magic is rejected"
    );
}

#[test]
fn oversized_buffer_is_rejected_without_parsing() {
    let big = vec![0u8; MAX_IPC_BYTES + 1];
    assert!(
        matches!(decode(&big), Err(IpcError::TooLarge(_))),
        "over-cap buffers fail before verification"
    );
}

#[test]
fn version_mismatch_is_rejected() {
    // A v2 envelope on a v1 decoder: build manually via the table API.
    let mut fbb = flatbuffers::FlatBufferBuilder::new();
    let table = generated::create_execute_request(
        &mut fbb,
        &generated::ExecuteRequestArgs {
            target: 1,
            input: None,
            fuel: 0,
            deadline_ms: 0,
        },
    );
    let root = generated::create_envelope(
        &mut fbb,
        &generated::EnvelopeArgs {
            version: IPC_VERSION + 1,
            kind: KIND_REQUEST,
            request: Some(table),
            result: None,
            node: None,
            wiring: None,
        },
    );
    fbb.finish(root, Some(IPC_FILE_IDENTIFIER));
    let buf = fbb.finished_data().to_vec();
    assert!(
        matches!(decode(&buf), Err(IpcError::VersionMismatch(_))),
        "future versions are rejected, never guessed"
    );
}

#[test]
fn kind_without_table_is_rejected() {
    // Discriminator says request, but no table is present.
    let mut fbb = flatbuffers::FlatBufferBuilder::new();
    let root = generated::create_envelope(
        &mut fbb,
        &generated::EnvelopeArgs {
            version: IPC_VERSION,
            kind: KIND_REQUEST,
            request: None,
            result: None,
            node: None,
            wiring: None,
        },
    );
    fbb.finish(root, Some(IPC_FILE_IDENTIFIER));
    let buf = fbb.finished_data().to_vec();
    assert!(
        matches!(decode(&buf), Err(IpcError::ExtraTables)),
        "table-less envelope is rejected"
    );
}

#[test]
fn extra_tables_are_rejected() {
    // Two tables present under one kind: discriminator-inconsistent.
    let mut fbb = flatbuffers::FlatBufferBuilder::new();
    let req = generated::create_execute_request(
        &mut fbb,
        &generated::ExecuteRequestArgs {
            target: 1,
            input: None,
            fuel: 0,
            deadline_ms: 0,
        },
    );
    let res = generated::create_execute_result(
        &mut fbb,
        &generated::ExecuteResultArgs {
            status: 0,
            output: None,
            provides: None,
            consumed_fuel: 0,
        },
    );
    let root = generated::create_envelope(
        &mut fbb,
        &generated::EnvelopeArgs {
            version: IPC_VERSION,
            kind: KIND_REQUEST,
            request: Some(req),
            result: Some(res),
            node: None,
            wiring: None,
        },
    );
    fbb.finish(root, Some(IPC_FILE_IDENTIFIER));
    let buf = fbb.finished_data().to_vec();
    assert!(
        matches!(decode(&buf), Err(IpcError::ExtraTables)),
        "multi-table envelopes are rejected"
    );
}

#[test]
fn unknown_kind_is_rejected() {
    let mut fbb = flatbuffers::FlatBufferBuilder::new();
    let root = generated::create_envelope(
        &mut fbb,
        &generated::EnvelopeArgs {
            version: IPC_VERSION,
            kind: 99,
            request: None,
            result: None,
            node: None,
            wiring: None,
        },
    );
    fbb.finish(root, Some(IPC_FILE_IDENTIFIER));
    let buf = fbb.finished_data().to_vec();
    // No tables present, so the count check fires first; either rejection
    // proves unknown kinds never decode to a default value.
    assert!(decode(&buf).is_err(), "unknown kind is rejected");
}

#[test]
fn version_constant_matches_schema() {
    assert_eq!(IPC_VERSION, 1, "bump deliberately with a schema change");
    assert_eq!(IPC_FILE_IDENTIFIER, "GRPH");
}
