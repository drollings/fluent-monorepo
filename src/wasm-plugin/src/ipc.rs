//! Verified FlatBuffers IPC for WASM plugin calls.
//!
//! Every buffer is verified (`flatbuffers::root`, which runs the generated
//! `Verifiable` impls) before any field is read, the file identifier is
//! checked, and the size cap is enforced up front. There is no
//! skip-validation sentinel: truncated, oversized, version-mismatched, or
//! discriminator-inconsistent buffers are errors, never silent empty
//! results. Only the sub-table matching the envelope `kind` may be present.

use thiserror::Error;

use crate::generated;

#[cfg(test)]
#[path = "../tests/ipc_goldens.rs"]
mod goldens;

/// Envelope format version. Bumped only with a schema change; decoders
/// reject anything else rather than guessing.
pub const IPC_VERSION: u32 = 1;

/// File identifier stamped on every buffer (`GRPH`, continuity with the
/// retired hand codec's magic).
pub const IPC_FILE_IDENTIFIER: &str = "GRPH";

/// Hard cap on accepted buffers (mirrors the retired codec's 64 MiB until
/// M13 removes it; enforced before verification).
pub const MAX_IPC_BYTES: usize = 64 * 1024 * 1024;

/// Envelope kind discriminants. Only the matching sub-table may be present.
pub const KIND_REQUEST: u8 = 1;
pub const KIND_RESULT: u8 = 2;
pub const KIND_NODE: u8 = 3;
pub const KIND_WIRING: u8 = 4;

#[derive(Error, Debug)]
pub enum IpcError {
    #[error("buffer exceeds cap ({0} > {MAX_IPC_BYTES})")]
    TooLarge(usize),
    #[error("bad file identifier")]
    BadIdentifier,
    #[error("unsupported version: {0}")]
    VersionMismatch(u32),
    #[error("unknown envelope kind: {0}")]
    UnknownKind(u8),
    #[error("kind {kind} has no payload table")]
    MissingPayload { kind: u8 },
    #[error("envelope carries tables beyond its kind")]
    ExtraTables,
    #[error("buffer is not a well-formed envelope")]
    Malformed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecuteRequestData {
    pub target: i64,
    pub input: Vec<u8>,
    pub fuel: u32,
    pub deadline_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecuteResultData {
    pub status: i8,
    pub output: Vec<u8>,
    pub provides: Vec<String>,
    /// Reserved for future guest-reported accounting. Always 0 on the wire
    /// until a milestone assigns it meaning; host enforcement never reads it.
    pub consumed_fuel: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentNodeData {
    pub id: i64,
    pub lod: Vec<String>,
    pub meta: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WiringNodeData {
    pub name: String,
    pub plugin_hash: Vec<u8>,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WiringEdgeData {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WiringData {
    pub generation: u64,
    pub nodes: Vec<WiringNodeData>,
    pub edges: Vec<WiringEdgeData>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Payload {
    Request(ExecuteRequestData),
    Result(ExecuteResultData),
    Node(ContentNodeData),
    Wiring(WiringData),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decoded {
    pub version: u32,
    pub payload: Payload,
}

fn finish_envelope(
    fbb: &mut flatbuffers::FlatBufferBuilder<'_>,
    root: generated::TableRef,
) -> Vec<u8> {
    fbb.finish(root, Some(IPC_FILE_IDENTIFIER));
    fbb.finished_data().to_vec()
}

/// Encode an execution request. `fuel`/`deadline_ms` are host budgets
/// recorded in the envelope; enforcement happens executor-side.
#[must_use]
pub fn encode_request(req: &ExecuteRequestData) -> Vec<u8> {
    let mut fbb = flatbuffers::FlatBufferBuilder::new();
    let input = if req.input.is_empty() {
        None
    } else {
        Some(generated::untyped(fbb.create_vector(&req.input)))
    };
    let table = generated::create_execute_request(
        &mut fbb,
        &generated::ExecuteRequestArgs {
            target: req.target,
            input,
            fuel: req.fuel,
            deadline_ms: req.deadline_ms,
        },
    );
    let root = generated::create_envelope(
        &mut fbb,
        &generated::EnvelopeArgs {
            version: IPC_VERSION,
            kind: KIND_REQUEST,
            request: Some(table),
            result: None,
            node: None,
            wiring: None,
        },
    );
    finish_envelope(&mut fbb, root)
}

/// Encode an execution result. `consumed_fuel` is written as given but
/// stays 0 in practice until guest-reported accounting gains meaning.
#[must_use]
pub fn encode_result(res: &ExecuteResultData) -> Vec<u8> {
    let mut fbb = flatbuffers::FlatBufferBuilder::new();
    let output = if res.output.is_empty() {
        None
    } else {
        Some(generated::untyped(fbb.create_vector(&res.output)))
    };
    let provides: Vec<generated::TableRef> = res
        .provides
        .iter()
        .map(|s| generated::untyped(fbb.create_string(s)))
        .collect();
    let provides = if provides.is_empty() {
        None
    } else {
        Some(generated::untyped(fbb.create_vector(&provides)))
    };
    let table = generated::create_execute_result(
        &mut fbb,
        &generated::ExecuteResultArgs {
            status: res.status,
            output,
            provides,
            consumed_fuel: res.consumed_fuel,
        },
    );
    let root = generated::create_envelope(
        &mut fbb,
        &generated::EnvelopeArgs {
            version: IPC_VERSION,
            kind: KIND_RESULT,
            request: None,
            result: Some(table),
            node: None,
            wiring: None,
        },
    );
    finish_envelope(&mut fbb, root)
}

/// Encode a content node (id + LOD texts + opaque meta).
#[must_use]
pub fn encode_node(node: &ContentNodeData) -> Vec<u8> {
    let mut fbb = flatbuffers::FlatBufferBuilder::new();
    let lod: Vec<generated::TableRef> = node
        .lod
        .iter()
        .map(|s| generated::untyped(fbb.create_string(s)))
        .collect();
    let lod = if lod.is_empty() {
        None
    } else {
        Some(generated::untyped(fbb.create_vector(&lod)))
    };
    let meta = if node.meta.is_empty() {
        None
    } else {
        Some(generated::untyped(fbb.create_vector(&node.meta)))
    };
    let table = generated::create_content_node(
        &mut fbb,
        &generated::ContentNodeArgs {
            id: node.id,
            lod,
            meta,
        },
    );
    let root = generated::create_envelope(
        &mut fbb,
        &generated::EnvelopeArgs {
            version: IPC_VERSION,
            kind: KIND_NODE,
            request: None,
            result: None,
            node: Some(table),
            wiring: None,
        },
    );
    finish_envelope(&mut fbb, root)
}

/// Encode a workspace wiring snapshot (generation + nodes + edges).
#[must_use]
pub fn encode_wiring(wiring: &WiringData) -> Vec<u8> {
    let mut fbb = flatbuffers::FlatBufferBuilder::new();
    let mut node_offsets = Vec::with_capacity(wiring.nodes.len());
    for node in &wiring.nodes {
        let name = generated::untyped(fbb.create_string(&node.name));
        let plugin_hash = if node.plugin_hash.is_empty() {
            None
        } else {
            Some(generated::untyped(fbb.create_vector(&node.plugin_hash)))
        };
        let bytes = if node.bytes.is_empty() {
            None
        } else {
            Some(generated::untyped(fbb.create_vector(&node.bytes)))
        };
        node_offsets.push(generated::create_wiring_node(
            &mut fbb,
            &generated::WiringNodeArgs {
                name: Some(name),
                plugin_hash,
                bytes,
            },
        ));
    }
    let nodes = if node_offsets.is_empty() {
        None
    } else {
        Some(generated::untyped(fbb.create_vector(&node_offsets)))
    };
    let mut edge_offsets = Vec::with_capacity(wiring.edges.len());
    for edge in &wiring.edges {
        let from = generated::untyped(fbb.create_string(&edge.from));
        let to = generated::untyped(fbb.create_string(&edge.to));
        edge_offsets.push(generated::create_wiring_edge(
            &mut fbb,
            &generated::WiringEdgeArgs {
                from: Some(from),
                to: Some(to),
            },
        ));
    }
    let edges = if edge_offsets.is_empty() {
        None
    } else {
        Some(generated::untyped(fbb.create_vector(&edge_offsets)))
    };
    let table = generated::create_wiring(
        &mut fbb,
        &generated::WiringArgs {
            generation: wiring.generation,
            nodes,
            edges,
        },
    );
    let root = generated::create_envelope(
        &mut fbb,
        &generated::EnvelopeArgs {
            version: IPC_VERSION,
            kind: KIND_WIRING,
            request: None,
            result: None,
            node: None,
            wiring: Some(table),
        },
    );
    finish_envelope(&mut fbb, root)
}

/// Decode and fully verify a buffer. Rejects oversized, misidentified,
/// version-mismatched, truncated, and kind-inconsistent buffers — never a
/// silent empty result.
pub fn decode(buf: &[u8]) -> Result<Decoded, IpcError> {
    if buf.len() > MAX_IPC_BYTES {
        return Err(IpcError::TooLarge(buf.len()));
    }
    if buf.len() < 8 || !flatbuffers::buffer_has_identifier(buf, IPC_FILE_IDENTIFIER, false) {
        return Err(IpcError::BadIdentifier);
    }
    // Full structural verification runs here; every read below operates on
    // a validated buffer, so field accessors stay total and safe.
    let envelope = generated::open_envelope(buf).map_err(|_| IpcError::Malformed)?;
    let version = envelope.version();
    if version != IPC_VERSION {
        return Err(IpcError::VersionMismatch(version));
    }
    let kind = envelope.kind();
    let request = envelope.request();
    let result = envelope.result();
    let node = envelope.node();
    let wiring = envelope.wiring();
    let present = usize::from(request.is_some())
        + usize::from(result.is_some())
        + usize::from(node.is_some())
        + usize::from(wiring.is_some());
    if present != 1 {
        // Zero tables means a corrupt/empty envelope; more than one means a
        // discriminator-inconsistent envelope. Either way: reject.
        return Err(IpcError::ExtraTables);
    }
    let payload = match kind {
        KIND_REQUEST => {
            let table = request.ok_or(IpcError::MissingPayload { kind })?;
            Payload::Request(ExecuteRequestData {
                target: table.target(),
                input: table.input(),
                fuel: table.fuel(),
                deadline_ms: table.deadline_ms(),
            })
        }
        KIND_RESULT => {
            let table = result.ok_or(IpcError::MissingPayload { kind })?;
            Payload::Result(ExecuteResultData {
                status: table.status(),
                output: table.output(),
                provides: table.provides(),
                consumed_fuel: table.consumed_fuel(),
            })
        }
        KIND_NODE => {
            let table = node.ok_or(IpcError::MissingPayload { kind })?;
            Payload::Node(ContentNodeData {
                id: table.id(),
                lod: table.lod(),
                meta: table.meta(),
            })
        }
        KIND_WIRING => {
            let table = wiring.ok_or(IpcError::MissingPayload { kind })?;
            let nodes = table
                .nodes()
                .into_iter()
                .map(|n| WiringNodeData {
                    name: n.name().unwrap_or_default().to_string(),
                    plugin_hash: n.plugin_hash(),
                    bytes: n.bytes(),
                })
                .collect();
            let edges = table
                .edges()
                .into_iter()
                .map(|e| WiringEdgeData {
                    from: e.from().unwrap_or_default().to_string(),
                    to: e.to().unwrap_or_default().to_string(),
                })
                .collect();
            Payload::Wiring(WiringData {
                generation: table.generation(),
                nodes,
                edges,
            })
        }
        other => return Err(IpcError::UnknownKind(other)),
    };
    // The `present != 1` check above already guarantees the payload table
    // matches; a kind byte naming an absent table falls into
    // `MissingPayload`, never a default-constructed value.
    Ok(Decoded { version, payload })
}
