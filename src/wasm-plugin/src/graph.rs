//! A named DAG of WASM work units with generation-guarded revision.
//!
//! The graph owns wiring only; execution snapshots `(generation, topo_order)`
//! at dispatch so a mutation can never change what an in-flight wave runs.
//! Every mutation validates *before* committing: unknown dependencies and
//! dependency cycles are rejected with the graph untouched and the
//! generation unbumped. Nodes provide their own names, so dependencies name
//! nodes directly; anything else is an unknown dependency.

use std::collections::HashMap;
use std::sync::Arc;

use fluent_dag::dep_graph::{DependencyGraph, GraphError};
use internment::ArcIntern;
use thiserror::Error;

use crate::node::WasmWorkUnit;
use crate::runtime::{WasmError, WasmRuntime};
use crate::snapshot::{HistoryEntry, HistoryOp, Snapshot, SnapshotNode};

/// Workspace revision failure: either the graph rejected the wiring or the
/// plugin failed to build. Variants stay distinct so callers can tell a
/// wiring mistake (fix the graph) from a bad artifact (fix the bytes).
#[derive(Error, Debug)]
pub enum WorkspaceError {
    #[error("graph error: {0}")]
    Graph(#[from] GraphError),
    #[error("plugin error: {0}")]
    Plugin(#[from] WasmError),
}

/// Interned-name key helper: dependency maps are keyed by interned names.
fn key(name: &str) -> ArcIntern<str> {
    name.into()
}

/// An immutable dispatch snapshot: the generation and topological order to
/// run. Owned data, never a live view — mutating the workspace afterwards
/// cannot change what an in-flight wave sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchSnapshot {
    pub generation: u64,
    pub order: Vec<ArcIntern<str>>,
}

/// A revision-guarded workspace of WASM work units.
pub struct WasmWorkspace {
    runtime: Arc<dyn WasmRuntime>,
    graph: DependencyGraph<ArcIntern<str>>,
    units: HashMap<ArcIntern<str>, Arc<WasmWorkUnit>>,
    /// Content-addressable artifact per node, recorded at add/swap time.
    /// Snapshots serialize these bytes, so restore rebuilds identical
    /// plugins without consulting any external store.
    bytes: HashMap<ArcIntern<str>, Vec<u8>>,
    history: Vec<HistoryEntry>,
    generation: u64,
}

impl WasmWorkspace {
    pub fn new(runtime: Arc<dyn WasmRuntime>) -> Self {
        Self {
            runtime,
            graph: DependencyGraph::new(),
            units: HashMap::new(),
            bytes: HashMap::new(),
            history: Vec::new(),
            generation: 0,
        }
    }

    /// Current revision. Bumped by every successful mutation, never by a
    /// rejected one.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn len(&self) -> usize {
        self.units.len()
    }

    pub fn is_empty(&self) -> bool {
        self.units.is_empty()
    }

    pub fn contains(&self, name: &str) -> bool {
        self.units.contains_key(&key(name))
    }

    /// Dependencies of a registered node, in registration order. The
    /// executor uses this to layer snapshots into waves.
    pub fn dependencies_of(&self, name: &str) -> Vec<ArcIntern<str>> {
        self.graph.deps_of(&key(name)).unwrap_or(&[]).to_vec()
    }

    pub fn get(&self, name: &str) -> Option<Arc<WasmWorkUnit>> {
        self.units.get(&key(name)).cloned()
    }

    /// Artifact bytes recorded for a node at add/swap time. Snapshots
    /// serialize these, so restore rebuilds identical plugins without
    /// consulting any external store.
    pub fn plugin_bytes(&self, name: &str) -> Option<Vec<u8>> {
        self.bytes.get(&key(name)).cloned()
    }

    /// Revision history: one entry per committed mutation. Restored
    /// workspaces keep the history they were snapshotted with, so lineage
    /// survives a snapshot round-trip.
    pub fn history(&self) -> &[HistoryEntry] {
        &self.history
    }

    fn record(&mut self, parent: u64, op: HistoryOp) -> u64 {
        self.generation += 1;
        let child = self.generation;
        self.history.push(HistoryEntry { parent, op, child });
        child
    }

    /// Add a unit built from `plugin_bytes` with its dependencies. Nodes
    /// provide their own names, so every dependency must name an
    /// already-registered node. The plugin is built before anything is
    /// committed, so an unloadable artifact rejects without touching the
    /// graph. Rejects duplicates, unknown dependencies, and
    /// self-dependencies with the graph untouched and the generation
    /// unbumped.
    pub fn add_unit(
        &mut self,
        name: &str,
        plugin_bytes: &[u8],
        depends: &[ArcIntern<str>],
    ) -> Result<u64, WorkspaceError> {
        let node: ArcIntern<str> = name.into();
        for dep in depends {
            if *dep == node {
                return Err(WorkspaceError::Graph(GraphError::CircularDependency(
                    format!("{name} depends on itself"),
                )));
            }
            if !self.graph.contains(dep) {
                return Err(WorkspaceError::Graph(GraphError::NodeNotFound(format!(
                    "{dep}"
                ))));
            }
        }
        let plugin = self.runtime.load_plugin(plugin_bytes)?;
        self.graph
            .register(&node, depends, std::slice::from_ref(&node))?;
        self.units
            .insert(node.clone(), Arc::new(WasmWorkUnit::new(name, plugin)));
        self.bytes.insert(node, plugin_bytes.to_vec());
        Ok(self.record(
            self.generation,
            HistoryOp::Add {
                name: name.to_string(),
            },
        ))
    }

    /// Replace a unit's dependency set. Validates unknown dependencies and
    /// cycles *before* touching the graph: a new edge `dep → name` closes a
    /// cycle exactly when `dep` already runs after `name`, i.e. when `dep`
    /// is in `dependents_of(name)` on the current graph.
    pub fn rewire(
        &mut self,
        name: &str,
        depends: &[ArcIntern<str>],
    ) -> Result<u64, WorkspaceError> {
        let key: ArcIntern<str> = name.into();
        if !self.graph.contains(&key) {
            return Err(WorkspaceError::Graph(GraphError::NodeNotFound(
                name.to_string(),
            )));
        }
        for dep in depends {
            if *dep == key {
                return Err(WorkspaceError::Graph(GraphError::CircularDependency(
                    format!("{name} depends on itself"),
                )));
            }
            if !self.graph.contains(dep) {
                return Err(WorkspaceError::Graph(GraphError::NodeNotFound(format!(
                    "{dep}"
                ))));
            }
            if self.graph.dependents_of(&key).contains(dep) {
                return Err(WorkspaceError::Graph(GraphError::CircularDependency(
                    format!("{dep} already runs after {name}"),
                )));
            }
        }
        // Validation passed; unregister + re-register is the update path
        // (there is no in-place mutation, and the checks above ran on the
        // unmodified graph).
        self.graph.unregister(&key);
        self.graph
            .register(&key, depends, std::slice::from_ref(&key))?;
        Ok(self.record(
            self.generation,
            HistoryOp::Rewire {
                name: name.to_string(),
            },
        ))
    }

    /// Remove a leaf unit. Nodes with dependents are rejected — dependents
    /// must be rewired or removed first, otherwise they would dangle on an
    /// unresolvable dependency.
    pub fn remove_unit(&mut self, name: &str) -> Result<u64, WorkspaceError> {
        let key: ArcIntern<str> = name.into();
        if !self.graph.contains(&key) {
            return Err(WorkspaceError::Graph(GraphError::NodeNotFound(
                name.to_string(),
            )));
        }
        if !self.graph.dependents_of(&key).is_empty() {
            return Err(WorkspaceError::Graph(GraphError::CircularDependency(
                format!("{name} still has dependents; rewire them first"),
            )));
        }
        self.graph.unregister(&key);
        self.units.remove(&key);
        self.bytes.remove(&key);
        Ok(self.record(
            self.generation,
            HistoryOp::Remove {
                name: name.to_string(),
            },
        ))
    }

    /// Hot-swap a unit's plugin bytes. The unit identity, wiring, and
    /// dependents are untouched — only the executable code changes, which
    /// is exactly the operation an evolutionary loop needs.
    pub fn swap_bytes(&mut self, name: &str, bytes: &[u8]) -> Result<u64, WorkspaceError> {
        let key: ArcIntern<str> = name.into();
        let unit = self
            .units
            .get(&key)
            .ok_or_else(|| WorkspaceError::Graph(GraphError::NodeNotFound(name.to_string())))?;
        let plugin = self.runtime.load_plugin(bytes)?;
        unit.swap_plugin(plugin);
        self.bytes.insert(key, bytes.to_vec());
        Ok(self.record(
            self.generation,
            HistoryOp::Swap {
                name: name.to_string(),
            },
        ))
    }

    /// Freeze the current revision for dispatch: generation plus
    /// topological order (dependencies before dependents). Owned data —
    /// later mutations cannot change what an in-flight wave runs.
    pub fn dispatch_snapshot(&self) -> Result<DispatchSnapshot, GraphError> {
        Ok(DispatchSnapshot {
            generation: self.generation,
            order: self.graph.topo_sort()?,
        })
    }

    /// Capture a portable snapshot: wiring, per-node artifact bytes, the
    /// generation, and the revision history. Nodes serialize in name order
    /// (not topo order) so snapshots are canonical across processes even
    /// when the dependency graph leaves tie order unspecified.
    pub fn snapshot(&self) -> Snapshot {
        let mut names: Vec<&ArcIntern<str>> = self.units.keys().collect();
        names.sort();
        Snapshot {
            generation: self.generation,
            nodes: names
                .into_iter()
                .map(|name| SnapshotNode {
                    name: name.to_string(),
                    depends: self
                        .graph
                        .deps_of(name)
                        .unwrap_or(&[])
                        .iter()
                        .map(ToString::to_string)
                        .collect(),
                    plugin_bytes: self.bytes.get(name).cloned().unwrap_or_default(),
                })
                .collect(),
            history: self.history.clone(),
        }
    }

    /// Rebuild a workspace from a snapshot: load every artifact first (so
    /// a bad artifact fails atomically, before anything is committed),
    /// then register the wiring. The restored generation and history match
    /// the snapshot, so lineage continues instead of restarting at zero.
    pub fn restore(
        runtime: Arc<dyn WasmRuntime>,
        snapshot: &Snapshot,
    ) -> Result<Self, WorkspaceError> {
        let mut loaded = Vec::with_capacity(snapshot.nodes.len());
        for node in &snapshot.nodes {
            loaded.push((node, runtime.load_plugin(&node.plugin_bytes)?));
        }
        let mut ws = WasmWorkspace {
            runtime,
            graph: DependencyGraph::new(),
            units: HashMap::new(),
            bytes: HashMap::new(),
            history: snapshot.history.clone(),
            generation: snapshot.generation,
        };
        let present: std::collections::HashSet<&str> =
            snapshot.nodes.iter().map(|n| n.name.as_str()).collect();
        for (node, plugin) in loaded {
            let name: ArcIntern<str> = node.name.as_str().into();
            let depends: Vec<ArcIntern<str>> =
                node.depends.iter().map(|d| d.as_str().into()).collect();
            for dep in &depends {
                if !present.contains(&**dep) {
                    return Err(WorkspaceError::Graph(GraphError::NodeNotFound(
                        dep.to_string(),
                    )));
                }
            }
            ws.graph
                .register(&name, &depends, std::slice::from_ref(&name))?;
            ws.units.insert(
                name.clone(),
                Arc::new(WasmWorkUnit::new(node.name.clone(), plugin)),
            );
            ws.bytes.insert(name, node.plugin_bytes.clone());
        }
        // Surface dependency cycles now rather than at first dispatch.
        ws.graph.topo_sort()?;
        Ok(ws)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{WasmError, WasmPlugin};

    struct MarkerPlugin {
        marker: Vec<u8>,
    }

    impl WasmPlugin for MarkerPlugin {
        fn call(&mut self, _payload: &[u8]) -> Result<Vec<u8>, WasmError> {
            Ok(self.marker.clone())
        }
    }

    fn runtime() -> Arc<dyn WasmRuntime> {
        struct BytesRuntime;
        impl WasmRuntime for BytesRuntime {
            fn load_plugin(&self, wasm_bytes: &[u8]) -> Result<Box<dyn WasmPlugin>, WasmError> {
                Ok(Box::new(MarkerPlugin {
                    marker: wasm_bytes.to_vec(),
                }))
            }
            fn load_plugin_from_file(
                &self,
                path: &std::path::Path,
            ) -> Result<Box<dyn WasmPlugin>, WasmError> {
                self.load_plugin(path.as_os_str().as_encoded_bytes())
            }
        }
        Arc::new(BytesRuntime)
    }

    fn two_node_workspace() -> WasmWorkspace {
        let mut ws = WasmWorkspace::new(runtime());
        ws.add_unit("a", b"a", &[]).expect("add a");
        ws.add_unit("b", b"b", &["a".into()]).expect("add b");
        ws
    }

    // Failure-mode probe: rewiring `a` to depend on `b` closes a cycle
    // (b already depends on a). A guard-less graph accepts it and the next
    // dispatch walks a cycle.
    #[test]
    fn cyclic_rewire_is_rejected_with_graph_unchanged() {
        let mut ws = two_node_workspace();
        let before = ws.generation();
        let result = ws.rewire("a", &["b".into()]);
        assert!(result.is_err(), "cycle-closing rewire must be rejected");
        assert_eq!(ws.generation(), before, "rejection bumps nothing");
        // The old wiring still dispatches: b still runs after a.
        let snap = ws.dispatch_snapshot().expect("snapshot");
        assert_eq!(snap.order, vec![key("a"), key("b")]);
    }

    #[test]
    fn unknown_dependency_is_rejected() {
        let mut ws = two_node_workspace();
        let before = ws.generation();
        assert!(ws.rewire("b", &["ghost".into()]).is_err());
        assert!(ws.add_unit("c", b"c", &["ghost".into()]).is_err());
        assert_eq!(ws.generation(), before, "rejection bumps nothing");
        assert!(!ws.contains("c"), "failed add leaves no node behind");
    }

    #[test]
    fn self_dependency_is_rejected() {
        let mut ws = WasmWorkspace::new(runtime());
        assert!(ws.add_unit("s", b"s", &["s".into()]).is_err());
    }

    #[test]
    fn duplicate_add_is_rejected() {
        let mut ws = two_node_workspace();
        assert!(ws.add_unit("a", b"a2", &[]).is_err());
    }

    #[test]
    fn generation_is_monotonic_across_successful_mutations() {
        let mut ws = WasmWorkspace::new(runtime());
        assert_eq!(ws.generation(), 0);
        ws.add_unit("a", b"a", &[]).expect("add");
        assert_eq!(ws.generation(), 1);
        ws.add_unit("b", b"b", &["a".into()]).expect("add");
        assert_eq!(ws.generation(), 2);
        ws.rewire("b", &[]).expect("rewire");
        assert_eq!(ws.generation(), 3);
        ws.swap_bytes("a", b"a2").expect("swap");
        assert_eq!(ws.generation(), 4);
        ws.remove_unit("b").expect("remove leaf");
        assert_eq!(ws.generation(), 5);
    }

    #[test]
    fn remove_depended_upon_node_is_rejected() {
        let mut ws = two_node_workspace();
        let before = ws.generation();
        assert!(
            ws.remove_unit("a").is_err(),
            "removing a depended-upon node would strand b"
        );
        assert_eq!(ws.generation(), before);
        assert!(ws.contains("a") && ws.contains("b"));
    }

    #[test]
    fn swap_bytes_updates_the_running_plugin() {
        use fluent_wvr::WvrWorkUnit;
        let mut ws = two_node_workspace();
        ws.swap_bytes("a", b"a2").expect("swap");
        // The recorded bytes follow the swap (snapshot lineage input).
        assert_eq!(ws.plugin_bytes("a").expect("bytes"), b"a2");
        let unit = ws.get("a").expect("unit present");
        let output = unit
            .execute(&fluent_wvr::WorkContext::default())
            .expect("execute");
        assert!(output.success, "swapped plugin still executes");
        assert_eq!(
            output.data.as_str(),
            Some("a2"),
            "executing unit serves the swapped bytes"
        );
    }

    // Failure-mode probe for in-flight isolation: a dispatch snapshot is
    // owned data. Mutating the workspace after snapshotting must leave the
    // snapshot untouched — a live-view design would fail this test by
    // showing the mutation to the in-flight wave.
    #[test]
    fn dispatch_snapshot_is_immune_to_later_mutation() {
        let mut ws = two_node_workspace();
        let snap = ws.dispatch_snapshot().expect("snapshot");
        let snap_generation = snap.generation;
        let snap_order = snap.order.clone();
        ws.add_unit("c", b"c", &["b".into()]).expect("add");
        assert_eq!(ws.generation(), snap_generation + 1, "workspace moved on");
        assert_eq!(snap.generation, snap_generation, "snapshot frozen");
        assert_eq!(snap.order, snap_order, "snapshot order frozen");
    }

    #[test]
    fn snapshot_orders_dependencies_before_dependents() {
        let ws = two_node_workspace();
        let snap = ws.dispatch_snapshot().expect("snapshot");
        assert_eq!(snap.order, vec![key("a"), key("b")]);
    }

    #[test]
    fn snapshot_captures_wiring_bytes_and_lineage() {
        let mut ws = two_node_workspace();
        ws.swap_bytes("b", b"b2").expect("swap");
        let snap = ws.snapshot();
        assert_eq!(snap.generation, 3);
        // Nodes serialize in name order regardless of insertion order.
        let names: Vec<&str> = snap.nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, vec!["a", "b"]);
        let b = snap.nodes.iter().find(|n| n.name == "b").expect("b");
        assert_eq!(b.depends, vec!["a".to_string()]);
        assert_eq!(b.plugin_bytes, b"b2");
        // Lineage records every committed revision in order.
        assert_eq!(snap.history.len(), 3);
        assert!(matches!(
            snap.history[2].op,
            crate::snapshot::HistoryOp::Swap { .. }
        ));
        assert_eq!((snap.history[2].parent, snap.history[2].child), (2, 3));
    }

    #[test]
    fn restore_rebuilds_equal_workspace() {
        let mut ws = two_node_workspace();
        ws.swap_bytes("b", b"b2").expect("swap");
        let snap = ws.snapshot();
        let json = serde_json::to_string(&snap).expect("serialize");
        let parsed: crate::snapshot::Snapshot = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed, snap, "snapshot survives a JSON round-trip");
        let restored = WasmWorkspace::restore(runtime(), &parsed).expect("restore");
        assert_eq!(restored.snapshot(), snap, "restored state matches");
    }

    #[test]
    fn restore_then_execute_matches_original() {
        use fluent_wvr::WvrWorkUnit;
        let mut ws = two_node_workspace();
        ws.swap_bytes("b", b"b2").expect("swap");
        let snap = ws.snapshot();
        let restored = WasmWorkspace::restore(runtime(), &snap).expect("restore");
        for name in ["a", "b"] {
            let before = ws
                .get(name)
                .expect("original unit")
                .execute(&fluent_wvr::WorkContext::default())
                .expect("original executes");
            let after = restored
                .get(name)
                .expect("restored unit")
                .execute(&fluent_wvr::WorkContext::default())
                .expect("restored executes");
            assert_eq!(
                after.data, before.data,
                "restored unit {name} behaves identically"
            );
        }
    }

    #[test]
    fn restore_rejects_unknown_dependency() {
        let mut snap = two_node_workspace().snapshot();
        snap.nodes.push(crate::snapshot::SnapshotNode {
            name: "ghost-child".into(),
            depends: vec!["missing".into()],
            plugin_bytes: b"x".to_vec(),
        });
        assert!(WasmWorkspace::restore(runtime(), &snap).is_err());
    }
}
