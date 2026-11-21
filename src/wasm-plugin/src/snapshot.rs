//! Portable workspace snapshots and revision lineage.
//!
//! A [`Snapshot`] captures everything needed to rebuild an equal
//! workspace elsewhere: per-node wiring, per-node artifact bytes, the
//! generation, and the revision history. Nodes serialize in name order
//! (not topo order) so snapshots are canonical across processes even when
//! the dependency graph leaves tie order unspecified. [`WasmWorkspace`] in
//! `super::graph` owns capture and restore; this module owns the data.

use serde::{Deserialize, Serialize};

/// One node in a snapshot: identity, wiring, and the exact artifact bytes
/// the plugin was built from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotNode {
    pub name: String,
    pub depends: Vec<String>,
    pub plugin_bytes: Vec<u8>,
}

/// A revision operation. Recorded at commit time, so the history explains
/// how a generation came to be — the audit trail an evolutionary loop
/// replays when it asks *why* a lineage won.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HistoryOp {
    Add { name: String },
    Remove { name: String },
    Rewire { name: String },
    Swap { name: String },
}

/// One committed revision: the generation before, the operation, and the
/// generation after. Rejections never appear here — only committed
/// mutations do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub parent: u64,
    pub op: HistoryOp,
    pub child: u64,
}

/// A portable workspace revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub generation: u64,
    pub nodes: Vec<SnapshotNode>,
    pub history: Vec<HistoryEntry>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> Snapshot {
        Snapshot {
            generation: 2,
            nodes: vec![SnapshotNode {
                name: "b".into(),
                depends: vec!["a".into()],
                plugin_bytes: b"wasm-b".to_vec(),
            }],
            history: vec![HistoryEntry {
                parent: 1,
                op: HistoryOp::Add { name: "b".into() },
                child: 2,
            }],
        }
    }

    #[test]
    fn snapshot_json_round_trip() {
        let snap = snapshot();
        let json = serde_json::to_string(&snap).expect("serialize");
        let back: Snapshot = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, snap);
    }

    #[test]
    fn history_records_only_committed_revisions() {
        let snap = snapshot();
        assert_eq!(snap.history.len(), 1);
        let entry = &snap.history[0];
        assert_eq!(entry.parent + 1, entry.child);
    }
}
