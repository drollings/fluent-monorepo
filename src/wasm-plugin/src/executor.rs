//! Supervised, capability-gated execution of workspace snapshots.
//!
//! Execution runs in dependency layers ("waves"): each wave registers its
//! ready units in one `SupervisedBatch` and awaits it before the next wave
//! starts, so a dependent never runs before its dependencies complete.
//! Per-node timeouts come from each unit's `default_timeout` (host fuel,
//! a task-value [T] bound on spend, never a statement about answer
//! quality); capability grants ride the batch's task-local installation —
//! the same mechanism `Scope::spawn` uses — while the surrounding `Scope`
//! owns the executor region so a panic unwinds through structured teardown
//! instead of leaking tasks. Results merge by node id in snapshot order,
//! never in completion order.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use fluent_concurrency::batch::{SupervisedBatch, SupervisedBatchConfig, SupervisedBatchEvent};
use fluent_concurrency::scope::Scope;
use fluent_wvr::{CapabilitySet, WorkContext, WorkError, WorkOutput, WvrComponent, WvrWorkUnit};
use internment::ArcIntern;

use crate::graph::{DispatchSnapshot, WasmWorkspace};

/// One node's outcome. `output` is `Err` for failed, cancelled, and
/// panicked tasks alike — the executor reports what happened, it does not
/// reinterpret task-value verdicts.
pub struct NodeOutcome {
    pub name: ArcIntern<str>,
    pub output: Result<WorkOutput, WorkError>,
}

/// Normalize every terminal batch event to a node outcome.
fn outcome_of(event: SupervisedBatchEvent) -> (ArcIntern<str>, Result<WorkOutput, WorkError>) {
    match event {
        SupervisedBatchEvent::Completed { name, output } => (name, Ok(output)),
        SupervisedBatchEvent::Failed { name, error } => (name, Err(error)),
        SupervisedBatchEvent::Cancelled { name, reason } => (
            name,
            Err(WorkError::execution_display(format!(
                "cancelled: {reason:?}"
            ))),
        ),
        SupervisedBatchEvent::Panicked { name, info } => (
            name,
            Err(WorkError::execution_display(format!("panicked: {info}"))),
        ),
    }
}

/// A generation-stamped, deterministically ordered execution report.
pub struct ExecutionReport {
    pub generation: u64,
    pub outcomes: Vec<NodeOutcome>,
}

pub struct Executor {
    runtime: Arc<dyn fluent_wvr::WvrRuntime>,
    caps: CapabilitySet,
    config: SupervisedBatchConfig,
}

impl Executor {
    pub fn new(runtime: Arc<dyn fluent_wvr::WvrRuntime>, caps: CapabilitySet) -> Self {
        Self {
            runtime,
            caps,
            config: SupervisedBatchConfig::default(),
        }
    }

    pub fn with_config(
        runtime: Arc<dyn fluent_wvr::WvrRuntime>,
        caps: CapabilitySet,
        config: SupervisedBatchConfig,
    ) -> Self {
        Self {
            runtime,
            caps,
            config,
        }
    }

    /// Execute `snapshot` against `workspace`. The snapshot may be older
    /// than the workspace's current generation — that is the in-flight
    /// semantic, not an error: the wave runs exactly what the snapshot
    /// froze.
    pub async fn execute(
        &self,
        workspace: &WasmWorkspace,
        snapshot: &DispatchSnapshot,
    ) -> ExecutionReport {
        // Structured teardown for the executor region; per-task grants are
        // installed by the batch itself (same CURRENT_CAPS mechanism as
        // Scope::spawn).
        let mut scope = Scope::new();
        let _guard = scope.defer();

        let mut by_name: HashMap<ArcIntern<str>, Result<WorkOutput, WorkError>> = HashMap::new();
        for wave in layers(workspace, &snapshot.order) {
            let mut batch = SupervisedBatch::new_with_config(
                Arc::clone(&self.runtime),
                self.caps.clone(),
                self.config,
            );
            for name in &wave {
                let Some(unit) = workspace.get(name) else {
                    continue;
                };
                let comp: Arc<dyn WvrComponent> = unit.clone();
                let timeout = unit.default_timeout();
                let ctx = WorkContext::for_unit_in_batch(&self.runtime, &self.caps, |c| {
                    c.timeout = timeout;
                });
                // Registration is infallible here: names come from a
                // validated snapshot, so no duplicates exist.
                let _ = batch.register_with_context(comp, ctx);
            }
            let summary = batch.await;
            for (name, output) in summary
                .completed
                .into_iter()
                .chain(summary.failed)
                .chain(summary.cancelled)
                .chain(summary.panicked)
                .map(outcome_of)
            {
                by_name.insert(name, output);
            }
        }
        let outcomes = snapshot
            .order
            .iter()
            .filter_map(|name| {
                by_name.remove(name).map(|output| NodeOutcome {
                    name: name.clone(),
                    output,
                })
            })
            .collect();
        ExecutionReport {
            generation: snapshot.generation,
            outcomes,
        }
    }
}

/// Layer a topological order into dependency waves: every node in a wave
/// has all its dependencies in earlier waves. A validated snapshot always
/// layers completely; an empty wave would mean a cycle, which validation
/// forbids, so layering stops instead of looping.
///
/// Readiness is the shared [`DependencyGraph`] computation
/// (`ready_nodes` over the satisfied set), not a second hand-rolled scan:
/// the graph is built once from the snapshot order plus
/// [`WasmWorkspace::dependencies_of`], and each wave takes the ready
/// subset in snapshot order. Failure and promotion stay entirely with the
/// caller — layering only groups, never decides.
fn layers(workspace: &WasmWorkspace, order: &[ArcIntern<str>]) -> Vec<Vec<ArcIntern<str>>> {
    use fluent_dag::dep_graph::DependencyGraph;
    let mut graph: DependencyGraph<ArcIntern<str>> = DependencyGraph::new();
    for name in order {
        // Snapshot names are unique (validated); a duplicate would mean
        // a stale snapshot, so skip rather than fail the whole layering.
        let _ = graph.register(name, &workspace.dependencies_of(name), &[]);
    }
    let mut satisfied: HashSet<ArcIntern<str>> = HashSet::new();
    let mut remaining: Vec<ArcIntern<str>> = order.to_vec();
    let mut waves = Vec::new();
    while !remaining.is_empty() {
        let ready_set: HashSet<ArcIntern<str>> =
            graph.ready_nodes(&satisfied).into_iter().collect();
        let mut ready = Vec::new();
        let mut rest = Vec::new();
        for name in remaining {
            if ready_set.contains(&name) {
                ready.push(name);
            } else {
                rest.push(name);
            }
        }
        if ready.is_empty() {
            break;
        }
        for name in &ready {
            satisfied.insert(name.clone());
        }
        remaining = rest;
        waves.push(ready);
    }
    waves
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::WasmWorkUnit;
    use crate::runtime::{WasmError, WasmPlugin, WasmRuntime};
    use fluent_concurrency::batch::SupervisedBatchConfig;
    use fluent_wvr::capability::{FsCapability, check_capability};
    use fluent_wvr::prelude::*;
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::Duration;

    struct SlowMarker {
        delay_ms: u64,
        marker: Vec<u8>,
    }

    impl WasmPlugin for SlowMarker {
        fn call(&mut self, _payload: &[u8]) -> Result<Vec<u8>, WasmError> {
            if self.delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(self.delay_ms));
            }
            Ok(self.marker.clone())
        }
    }

    /// Behavior table: artifact bytes map to (call delay, marker output).
    /// Delay lives in the plugin (call time), never in the loader, so
    /// scheduling behavior is reproducible from the bytes alone.
    struct BehaviorRuntime {
        behaviors: Mutex<BehaviorTable>,
    }

    /// Artifact bytes → (call delay in ms, marker output).
    type BehaviorTable = HashMap<Vec<u8>, (u64, Vec<u8>)>;

    impl BehaviorRuntime {
        fn new() -> Self {
            Self {
                behaviors: Mutex::new(HashMap::new()),
            }
        }

        fn register(&self, bytes: &[u8], delay_ms: u64, marker: &[u8]) {
            self.behaviors
                .lock()
                .unwrap()
                .insert(bytes.to_vec(), (delay_ms, marker.to_vec()));
        }
    }

    impl crate::runtime::WasmRuntime for BehaviorRuntime {
        fn load_plugin(&self, wasm_bytes: &[u8]) -> Result<Box<dyn WasmPlugin>, WasmError> {
            let (delay_ms, marker) = self
                .behaviors
                .lock()
                .unwrap()
                .get(wasm_bytes)
                .cloned()
                .unwrap_or((0, wasm_bytes.to_vec()));
            Ok(Box::new(SlowMarker { delay_ms, marker }))
        }
        fn load_plugin_from_file(
            &self,
            path: &std::path::Path,
        ) -> Result<Box<dyn WasmPlugin>, WasmError> {
            self.load_plugin(path.as_os_str().as_encoded_bytes())
        }
    }

    fn workspace_with(order: &[(&str, u64, &[&str])]) -> WasmWorkspace {
        // (name, delay_ms, depends)
        let rt = Arc::new(BehaviorRuntime::new());
        let mut ws = WasmWorkspace::new(rt.clone());
        for (name, delay, deps) in order {
            let bytes = format!("plugin:{name}").into_bytes();
            rt.register(&bytes, *delay, &format!("ran:{name}").into_bytes());
            let depends: Vec<ArcIntern<str>> = deps.iter().map(|d| ArcIntern::from(*d)).collect();
            ws.add_unit(name, &bytes, &depends).expect("add");
        }
        ws
    }

    struct EchoRuntime;

    impl crate::runtime::WasmRuntime for EchoRuntime {
        fn load_plugin(&self, wasm_bytes: &[u8]) -> Result<Box<dyn WasmPlugin>, WasmError> {
            struct Echo(Vec<u8>);
            impl WasmPlugin for Echo {
                fn call(&mut self, _payload: &[u8]) -> Result<Vec<u8>, WasmError> {
                    Ok(self.0.clone())
                }
            }
            Ok(Box::new(Echo(wasm_bytes.to_vec())))
        }
        fn load_plugin_from_file(
            &self,
            path: &std::path::Path,
        ) -> Result<Box<dyn WasmPlugin>, WasmError> {
            self.load_plugin(path.as_os_str().as_encoded_bytes())
        }
    }

    fn executor() -> Executor {
        Executor::new(fluent_concurrency::tokio_runtime(), CapabilitySet::new())
    }

    fn ok_names(report: &ExecutionReport) -> Vec<String> {
        report
            .outcomes
            .iter()
            .map(|o| {
                assert!(o.output.is_ok(), "node {} failed", o.name);
                o.name.to_string()
            })
            .collect()
    }

    fn snap_names(snap: &DispatchSnapshot) -> Vec<String> {
        snap.order.iter().map(ToString::to_string).collect()
    }

    #[tokio::test]
    async fn chain_executes_in_dependency_order() {
        let ws = workspace_with(&[("a", 20, &[]), ("b", 0, &["a"]), ("c", 0, &["b"])]);
        let snap = ws.dispatch_snapshot().expect("snapshot");
        let report = executor().execute(&ws, &snap).await;
        assert_eq!(report.generation, snap.generation);
        assert_eq!(ok_names(&report), vec!["a", "b", "c"]);
    }

    #[tokio::test]
    async fn merge_follows_snapshot_order_not_completion_order() {
        // The report must name the same nodes in the same order as the
        // snapshot, even though completion order inside the wave differs
        // (the slow node finishes last). Merge iterates `snapshot.order`,
        // never completion order.
        let ws = workspace_with(&[("slow", 100, &[]), ("fast", 0, &[])]);
        let snap = ws.dispatch_snapshot().expect("snapshot");
        assert_eq!(snap.order.len(), 2);
        let first = executor().execute(&ws, &snap).await;
        let second = executor().execute(&ws, &snap).await;
        assert_eq!(ok_names(&first), snap_names(&snap));
        assert_eq!(
            ok_names(&first),
            ok_names(&second),
            "same snapshot replays identically"
        );
        // And every node really did run (nothing skipped for speed).
        assert!(
            first.outcomes.iter().all(|o| o.output.is_ok()),
            "every node ran"
        );
    }

    #[tokio::test]
    async fn empty_snapshot_reports_empty() {
        let ws = WasmWorkspace::new(Arc::new(EchoRuntime));
        let snap = ws.dispatch_snapshot().expect("snapshot");
        let report = executor().execute(&ws, &snap).await;
        assert!(report.outcomes.is_empty(), "expected empty");
    }

    fn wave_names(waves: &[Vec<ArcIntern<str>>]) -> Vec<Vec<String>> {
        waves
            .iter()
            .map(|w| w.iter().map(ToString::to_string).collect())
            .collect()
    }

    /// Readiness groups fork/join without a second scheduler: `left` and
    /// `right` share a wave after `base`, `join` waits for both. The
    /// shared `DependencyGraph::ready_nodes` computation drives the
    /// grouping (snapshot order preserved); failure and promotion stay
    /// with the caller. A dependency cycle stops instead of hanging.
    #[test]
    fn layers_groups_diamond_in_snapshot_order() {
        let ws = workspace_with(&[
            ("base", 0, &[]),
            ("left", 0, &["base"]),
            ("right", 0, &["base"]),
            ("join", 0, &["left", "right"]),
        ]);
        let order: Vec<ArcIntern<str>> = ["base", "left", "right", "join"]
            .iter()
            .map(|s| ArcIntern::from(*s))
            .collect();
        let waves = wave_names(&layers(&ws, &order));
        assert_eq!(
            waves,
            vec![
                vec!["base".to_string()],
                vec!["left".to_string(), "right".to_string()],
                vec!["join".to_string()],
            ],
            "diamond waves: {waves:?}"
        );
        // Unconstructible cycles need no runtime guard here: `add_unit`
        // and snapshot validation already refuse unknown deps and
        // self-loops, so every constructed snapshot layers completely.
        // The break-on-empty arm stays as unreachable defense-in-depth.
    }

    #[tokio::test]
    async fn stale_snapshot_runs_what_it_froze() {
        let mut ws = workspace_with(&[("a", 0, &[])]);
        let snap = ws.dispatch_snapshot().expect("snapshot");
        ws.add_unit("b", b"plugin:b", &[]).expect("add");
        assert_eq!(ws.generation(), snap.generation + 1, "workspace moved on");
        let report = executor().execute(&ws, &snap).await;
        assert_eq!(report.generation, snap.generation);
        assert_eq!(ok_names(&report), vec!["a"]);
    }

    struct FailUnit {
        name: ArcIntern<str>,
        timeout_ms: u64,
    }

    impl WvrWorkUnit for FailUnit {
        fn name(&self) -> &str {
            &self.name
        }
        fn depends(&self) -> &[ArcIntern<str>] {
            &[]
        }
        fn provides(&self) -> &[ArcIntern<str>] {
            &[]
        }
        fn execute(&self, _ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
            // Retryable and instant: the batch burns the backoff sleep,
            // where the host timeout fires. This is the only way a
            // synchronous unit surfaces Cancelled(Timeout) — a blocking
            // body itself completes late instead (batch contract).
            Err(WorkError::Dependency("boom".into()))
        }
        fn default_timeout(&self) -> Duration {
            Duration::from_millis(self.timeout_ms)
        }
    }

    impl WvrFieldAccess for FailUnit {
        fn set_field(&mut self, _: &str, _: &str) -> Result<(), FieldError> {
            Err(FieldError::NotFound("none".into()))
        }
        fn get_field(&self, _: &str) -> Result<String, FieldError> {
            Err(FieldError::NotFound("none".into()))
        }
        fn field_names(&self) -> &'static [&'static str] {
            &[]
        }
    }

    impl WvrDescribable for FailUnit {
        fn describe(&self) -> serde_json::Value {
            serde_json::json!({})
        }
    }

    impl_wvr_component!(FailUnit);

    // Host fuel bounds the await/retry loop, never a blocking body: a
    // synchronous plugin that overruns its deadline still completes (late)
    // rather than being killed mid-call. That is the workspace-wide batch
    // contract, not a hole in this executor — retryable failures are the
    // path that surfaces Cancelled(Timeout), pinned below.
    #[tokio::test]
    async fn blocking_body_completes_late_never_cancelled() {
        // Drive one slow unit through a batch shaped like an executor
        // wave: the 50ms budget expires mid-call and the unit still
        // completes, because host fuel bounds the await/retry loop.
        let rt = Arc::new(BehaviorRuntime::new());
        rt.register(b"slow", 200, b"late");
        let plugin = rt.load_plugin(b"slow").expect("load");
        let unit: Arc<dyn WvrComponent> = Arc::new(WasmWorkUnit::new("slow", plugin));
        let mut batch =
            SupervisedBatch::new(fluent_concurrency::tokio_runtime(), CapabilitySet::new());
        let ctx = WorkContext::for_unit_in_batch(
            &fluent_concurrency::tokio_runtime(),
            &CapabilitySet::new(),
            |c| {
                c.timeout = Duration::from_millis(50);
            },
        );
        batch.register_with_context(unit, ctx).expect("register");
        let summary = batch.await;
        assert_eq!(summary.cancelled.len(), 0, "blocking body is not cancelled");
        assert_eq!(summary.completed.len(), 1, "blocking body completes late");
    }

    #[tokio::test]
    async fn retryable_fast_failure_hits_host_timeout() {
        let config = SupervisedBatchConfig {
            backoff_base: Duration::from_secs(10),
            backoff_jitter_pct: 0,
            ..SupervisedBatchConfig::default()
        };
        let mut batch = SupervisedBatch::new_with_config(
            fluent_concurrency::tokio_runtime(),
            CapabilitySet::new(),
            config,
        );
        let comp: Arc<dyn WvrComponent> = Arc::new(FailUnit {
            name: ArcIntern::from("flaky"),
            timeout_ms: 100,
        });
        // max_retries > 0 is what lets the deadline fire inside the
        // backoff sleep; with zero retries the failure just fails.
        let ctx = WorkContext::for_unit_in_batch(
            &fluent_concurrency::tokio_runtime(),
            &CapabilitySet::new(),
            |c| {
                c.timeout = Duration::from_millis(100);
                c.max_retries = 5;
            },
        );
        batch.register_with_context(comp, ctx).expect("register");
        let summary = batch.await;
        assert_eq!(summary.completed.len(), 0);
        assert_eq!(summary.cancelled.len(), 1, "deadline fires in backoff");
        let msg = format!("{:?}", summary.cancelled[0]);
        assert!(
            msg.contains("Timeout"),
            "cancel reason names Timeout: {msg}"
        );
    }

    struct CapUnit;

    impl WvrWorkUnit for CapUnit {
        fn name(&self) -> &str {
            "cap_protected"
        }
        fn depends(&self) -> &[ArcIntern<str>] {
            &[]
        }
        fn provides(&self) -> &[ArcIntern<str>] {
            &[]
        }
        fn execute(&self, _ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
            check_capability(&FsCapability::new())
                .map_err(|e| WorkError::execution_display(e.to_string()))?;
            Ok(WorkOutput::ok("gated ok"))
        }
    }

    impl WvrFieldAccess for CapUnit {
        fn set_field(&mut self, _: &str, _: &str) -> Result<(), FieldError> {
            Err(FieldError::NotFound("none".into()))
        }
        fn get_field(&self, _: &str) -> Result<String, FieldError> {
            Err(FieldError::NotFound("none".into()))
        }
        fn field_names(&self) -> &'static [&'static str] {
            &[]
        }
    }

    impl WvrDescribable for CapUnit {
        fn describe(&self) -> serde_json::Value {
            serde_json::json!({})
        }
    }

    impl_wvr_component!(CapUnit);

    async fn run_single(
        unit: Arc<dyn WvrComponent>,
        caps: CapabilitySet,
    ) -> Result<WorkOutput, WorkError> {
        let caps_for_ctx = caps.clone();
        let mut batch = SupervisedBatch::new(fluent_concurrency::tokio_runtime(), caps);
        // Mimic the executor wave: default-timeout context, single node.
        // The context must carry the same grants as the batch or the
        // gate under test is the harness, not the capability.
        let ctx = WorkContext::for_unit_in_batch(
            &fluent_concurrency::tokio_runtime(),
            &caps_for_ctx,
            |_| {},
        );
        batch.register_with_context(unit, ctx).expect("register");
        let summary = batch.await;
        assert_eq!(summary.completed.len() + summary.failed.len(), 1);
        if let Some(e) = summary.completed.into_iter().next() {
            let SupervisedBatchEvent::Completed { output, .. } = e else {
                unreachable!()
            };
            Ok(output)
        } else {
            let e = summary.failed.into_iter().next().expect("failed");
            let SupervisedBatchEvent::Failed { error, .. } = e else {
                unreachable!()
            };
            Err(error)
        }
    }

    #[tokio::test]
    async fn denied_capability_fails_closed() {
        let unit: Arc<dyn WvrComponent> = Arc::new(CapUnit);
        assert!(
            run_single(unit, CapabilitySet::new()).await.is_err(),
            "no grant means no execution"
        );
    }

    #[tokio::test]
    async fn granted_capability_executes() {
        let unit: Arc<dyn WvrComponent> = Arc::new(CapUnit);
        let caps = CapabilitySet::new().with(FsCapability::new());
        let output = run_single(unit, caps).await.expect("granted runs");
        assert!(output.success);
    }
}
