//! Staged pipeline tests: discover/parse/index contract, manifest
//! round-trip, per-file isolation, and supervision composition
//! (panic containment, dependency cancel, timeout cancel). Included
//! via `#[path]` forwarder, per repo convention. Hermetic: tempdirs,
//! virtual time for the timeout test, no network, no model.

use super::pipeline::{drive_wave, run_pipeline, run_stages, ParseUnit, PipelineStats};
use fluent_wvr::{CapabilitySet, WorkContext, WorkError, WorkOutput, WvrRuntime, WvrWorkUnit};
use internment::ArcIntern;
use std::path::Path;
use std::sync::Arc;

fn fixture(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    for (rel, body) in files {
        let path = dir.path().join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("mkdirs");
        }
        std::fs::write(&path, body).expect("write");
    }
    dir
}

fn runtime() -> Arc<dyn WvrRuntime> {
    fluent_concurrency::tokio_runtime()
}

fn caps() -> CapabilitySet {
    CapabilitySet::new()
}

async fn run(dir: &Path, out: &str) -> PipelineStats {
    run_pipeline(dir, &dir.join(out), runtime(), &caps())
        .await
        .expect("pipeline runs clean on fixtures")
}

#[tokio::test]
async fn discover_lists_rust_files_sorted() {
    let dir = fixture(&[
        ("b.rs", "pub fn b() {}\n"),
        ("a.rs", "pub fn a() {}\n"),
        ("notes.txt", "not rust\n"),
    ]);
    let stats = run(dir.path(), "out.jsonl").await;
    assert!(stats.errors.is_empty());
    let text = std::fs::read_to_string(dir.path().join("out.jsonl")).expect("manifest");
    let paths: Vec<String> = text
        .lines()
        .map(|line| {
            serde_json::from_str::<serde_json::Value>(line).expect("json row")["path"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(paths, vec!["a.rs".to_string(), "b.rs".to_string()]);
    assert_eq!(
        stats.stages_run,
        vec!["discover", "parse", "index", "resolve", "embed", "write"]
    );
}

#[tokio::test]
async fn parse_records_size_and_hash() {
    let body = "pub fn a() -> u64 {\n    1\n}\n";
    let dir = fixture(&[("a.rs", body)]);
    let stats = run(dir.path(), "out.jsonl").await;
    assert_eq!(stats.files_seen, 1);
    assert_eq!(stats.files_parsed, 1);
    let text = std::fs::read_to_string(dir.path().join("out.jsonl")).expect("manifest");
    let row: serde_json::Value = serde_json::from_str(text.trim()).expect("json row");
    assert_eq!(row["path"], "a.rs");
    assert_eq!(row["size_bytes"], body.len() as u64);
    assert_eq!(row["hash"].as_str().unwrap().len(), 64, "blake3 hex digest");
}

#[tokio::test]
async fn empty_input_runs_clean() {
    let dir = fixture(&[]);
    let stats = run(dir.path(), "out.jsonl").await;
    assert_eq!(stats.files_seen, 0);
    assert_eq!(stats.files_parsed, 0);
    assert!(stats.errors.is_empty());
    let text = std::fs::read_to_string(dir.path().join("out.jsonl")).expect("manifest");
    assert!(text.is_empty(), "empty manifest, no rows");
}

#[tokio::test]
async fn unreadable_file_counts_as_stat_not_failure() {
    let dir = fixture(&[("a.rs", "pub fn a() {}\n")]);
    let missing = dir.path().join("missing.rs").to_string_lossy().into_owned();
    let present = dir.path().join("a.rs").to_string_lossy().into_owned();
    // Seed the store directly and run one stage: per-file isolation
    // is a unit contract, not a pipeline accident.
    use fluent_wvr::store::OutputStore;
    let outputs = OutputStore::default();
    outputs.set("pipeline.root", dir.path().to_path_buf());
    outputs.set("files.discovered", vec![present, missing]);
    let ctx = WorkContext {
        outputs,
        ..Default::default()
    };
    let out = ParseUnit::new()
        .execute(&ctx)
        .expect("parse never fails the wave");
    assert!(out.success);
    let stats: Arc<PipelineStats> = ctx.outputs.get("pipeline.stats").expect("stats recorded");
    assert_eq!(stats.files_parsed, 1);
    assert_eq!(stats.errors.len(), 1);
}

#[tokio::test]
async fn write_manifest_round_trips_in_input_order() {
    let dir = fixture(&[("b.rs", "pub fn b() {}\n"), ("a.rs", "pub fn a() {}\n")]);
    run(dir.path(), "out.jsonl").await;
    let text = std::fs::read_to_string(dir.path().join("out.jsonl")).expect("manifest");
    let rows: Vec<serde_json::Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).expect("json row"))
        .collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["path"], "a.rs");
    assert_eq!(rows[1]["path"], "b.rs");
}

#[tokio::test]
async fn parse_stores_symbol_tables_without_changing_fragments() {
    let dir = fixture(&[
        ("a.rs", "pub fn alpha() {}\n"),
        ("b.py", "def beta():\n    pass\n"),
    ]);
    use fluent_wvr::store::OutputStore;
    let outputs = OutputStore::default();
    outputs.set("pipeline.root", dir.path().to_path_buf());
    outputs.set(
        "files.discovered",
        vec!["a.rs".to_string(), "b.py".to_string()],
    );
    let ctx = WorkContext {
        outputs,
        ..Default::default()
    };
    ParseUnit::new()
        .execute(&ctx)
        .expect("parse never fails the wave");
    let tables: Arc<Vec<super::extract::FileSymbols>> = ctx
        .outputs
        .get(super::extract::FILE_SYMBOLS_KEY)
        .expect("symbol tables recorded");
    let mut names: Vec<&str> = tables
        .iter()
        .flat_map(|table| table.symbols.iter().map(|symbol| symbol.name.as_str()))
        .collect();
    names.sort_unstable();
    assert_eq!(names, vec!["alpha", "beta"]);
    let fragments: Arc<Vec<super::pipeline::Fragment>> = ctx
        .outputs
        .get("fragments.parsed")
        .expect("fragments recorded");
    assert_eq!(fragments.len(), 2);
}

#[tokio::test]
async fn write_manifest_rows_carry_only_identity_triple() {
    let dir = fixture(&[("a.rs", "pub fn alpha() {}\n")]);
    run(dir.path(), "out.jsonl").await;
    let text = std::fs::read_to_string(dir.path().join("out.jsonl")).expect("manifest");
    for line in text.lines() {
        let row: serde_json::Value = serde_json::from_str(line).expect("json row");
        let mut keys: Vec<&str> = row
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, vec!["hash", "path", "size_bytes"]);
    }
}
struct Probe {
    name: &'static str,
    mode: ProbeMode,
    deps: Vec<ArcIntern<str>>,
    provides: Vec<ArcIntern<str>>,
    timeout: Option<std::time::Duration>,
    ran: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProbeMode {
    Ok,
    Panic,
    AlwaysDepFail,
}

impl Probe {
    fn ok(name: &'static str) -> Self {
        Self::named(name, ProbeMode::Ok)
    }
}

impl Probe {
    fn named(name: &'static str, mode: ProbeMode) -> Self {
        Self {
            name,
            mode,
            deps: Vec::new(),
            provides: Vec::new(),
            timeout: None,
            ran: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }
}

impl WvrWorkUnit for Probe {
    fn name(&self) -> &str {
        self.name
    }

    fn depends(&self) -> &[ArcIntern<str>] {
        &self.deps
    }

    fn provides(&self) -> &[ArcIntern<str>] {
        &self.provides
    }

    fn default_timeout(&self) -> std::time::Duration {
        self.timeout.unwrap_or(std::time::Duration::from_secs(30))
    }

    fn execute(&self, _ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        self.ran.store(true, std::sync::atomic::Ordering::SeqCst);
        match self.mode {
            ProbeMode::Ok => Ok(WorkOutput::ok("ok")),
            ProbeMode::Panic => panic!("probe panic"),
            ProbeMode::AlwaysDepFail => Err(WorkError::Dependency("probe dep".to_string())),
        }
    }
}

fn probe_names(
    summary: &fluent_concurrency::batch::SupervisedBatchSummary,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    use fluent_concurrency::batch::SupervisedBatchEvent as Event;
    let names = |events: &[Event]| {
        let mut out: Vec<String> = events
            .iter()
            .map(|event| match event {
                Event::Completed { name, .. }
                | Event::Failed { name, .. }
                | Event::Panicked { name, .. }
                | Event::Cancelled { name, .. } => name.to_string(),
            })
            .collect();
        out.sort();
        out
    };
    (
        names(&summary.completed),
        names(&summary.panicked),
        names(&summary.cancelled),
    )
}

#[tokio::test]
async fn drive_wave_runs_one_wave_and_reports_names() {
    let outputs = fluent_wvr::store::OutputStore::default();
    let units: Vec<Arc<dyn WvrWorkUnit>> = vec![Arc::new(Probe::ok("solo"))];
    let summary = drive_wave(units, &outputs, runtime(), &caps())
        .await
        .expect("drive resolves");
    let (completed, panicked, cancelled) = probe_names(&summary);
    assert_eq!(completed, vec!["solo".to_string()]);
    assert!(panicked.is_empty());
    assert!(cancelled.is_empty());
}

/// Panic containment under wave scheduling: the panicking provider's
/// wave reports it, later waves never spawn, and the dependent never
/// runs. Within-wave cancellation is framework behavior (covered by
/// the timeout composition test below); across waves the guarantee
/// is structural — the dependent cannot run because its wave never
/// starts. A within-wave "dependent cancels" test would be racy by
/// construction (the batch spawns every registered unit up front),
/// so the deterministic version asserts non-execution instead.
#[tokio::test]
async fn panic_is_contained_and_dependents_never_run() {
    let outputs = fluent_wvr::store::OutputStore::default();
    let mut panic_unit = Probe::named("panic", ProbeMode::Panic);
    panic_unit.provides = vec![ArcIntern::from("asset")];
    let independent = Probe::ok("independent");
    let independent_ran = independent.ran.clone();
    let mut dependent = Probe::ok("dependent");
    dependent.deps = vec![ArcIntern::from("asset")];
    let dependent_ran = dependent.ran.clone();
    let units: Vec<Arc<dyn WvrWorkUnit>> = vec![
        Arc::new(independent),
        Arc::new(panic_unit),
        Arc::new(dependent),
    ];
    let Err(error) = run_stages(units, &outputs, runtime(), &caps()).await else {
        panic!("panicking provider must fail the plan");
    };
    assert!(
        matches!(error, crate::pipeline::PipelineError::StagePanicked(_)),
        "expected StagePanicked, got {error:?}"
    );
    assert!(
        independent_ran.load(std::sync::atomic::Ordering::SeqCst),
        "ready independent unit still runs"
    );
    assert!(
        !dependent_ran.load(std::sync::atomic::Ordering::SeqCst),
        "dependent wave never starts"
    );
}

/// A failed (non-panicking) provider also stops the plan before the
/// dependent's wave: no half-built facts flow downstream.
#[tokio::test]
async fn failed_provider_stops_dependent_wave() {
    let outputs = fluent_wvr::store::OutputStore::default();
    let mut failing = Probe::named("failing", ProbeMode::AlwaysDepFail);
    failing.provides = vec![ArcIntern::from("asset")];
    let mut dependent = Probe::ok("dependent");
    dependent.deps = vec![ArcIntern::from("asset")];
    let dependent_ran = dependent.ran.clone();
    let units: Vec<Arc<dyn WvrWorkUnit>> = vec![
        Arc::new(Probe::ok("independent")),
        Arc::new(failing),
        Arc::new(dependent),
    ];
    let Err(error) = run_stages(units, &outputs, runtime(), &caps()).await else {
        panic!("failing provider must fail the plan");
    };
    assert!(
        matches!(error, crate::pipeline::PipelineError::StageFailed(_)),
        "expected StageFailed, got {error:?}"
    );
    assert!(
        !dependent_ran.load(std::sync::atomic::Ordering::SeqCst),
        "dependent wave never starts"
    );
}

#[tokio::test(start_paused = true)]
async fn timeout_cancels_a_never_ready_unit() {
    tokio::time::resume();
    // Always-dep-fail with generous retries and a 50ms budget: the
    // backoff outlives the budget, so the supervisor cancels with
    // `Timeout` instead of failing. Mirrors the framework's own
    // timeout shape through lodestar's registration path.
    let outputs = fluent_wvr::store::OutputStore::default();
    let unit = Probe {
        name: "slow",
        mode: ProbeMode::AlwaysDepFail,
        deps: Vec::new(),
        provides: Vec::new(),
        timeout: Some(std::time::Duration::from_millis(50)),
        ran: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    };
    let mut batch = fluent_concurrency::batch::SupervisedBatch::new(runtime(), caps());
    let store = outputs.clone();
    let ctx = WorkContext::for_unit_in_batch(&runtime(), &caps(), move |ctx| {
        ctx.outputs = store;
        ctx.timeout = std::time::Duration::from_millis(50);
        ctx.max_retries = 100;
    });
    batch
        .register_work_unit_with_context(Arc::new(unit), ctx)
        .expect("register");
    let summary = batch.await;
    assert_eq!(summary.completed.len(), 0);
    assert_eq!(summary.panicked.len(), 0);
    assert_eq!(summary.cancelled.len(), 1);
    match &summary.cancelled[0] {
        fluent_concurrency::batch::SupervisedBatchEvent::Cancelled { name, reason } => {
            assert_eq!(&**name, "slow");
            assert!(
                matches!(reason, fluent_concurrency::batch::CancelReason::Timeout),
                "cancelled for timeout, got {reason:?}"
            );
        }
        other => panic!("expected Cancelled(Timeout), got {other:?}"),
    }
}

#[tokio::test]
async fn parse_shards_merge_deterministically() {
    let dir = fixture(&[
        ("b.rs", "pub fn b() {}\n"),
        ("a.rs", "pub fn a() {}\n"),
        ("c.py", "def c():\n    pass\n"),
        ("d.rs", "pub fn d() {}\n"),
    ]);
    let rels = vec![
        "a.rs".to_string(),
        "b.rs".to_string(),
        "c.py".to_string(),
        "d.rs".to_string(),
    ];
    std::env::set_var("LODESTAR_PARSE_SHARDS", "1");
    let (one_f, one_t, one_s) =
        super::pipeline::parse_files(dir.path(), &rels, runtime(), &caps())
            .await
            .expect("one shard holds");
    std::env::set_var("LODESTAR_PARSE_SHARDS", "4");
    let (four_f, four_t, four_s) =
        super::pipeline::parse_files(dir.path(), &rels, runtime(), &caps())
            .await
            .expect("four shards hold");
    std::env::remove_var("LODESTAR_PARSE_SHARDS");
    assert_eq!(one_f, four_f, "fragments byte-identical across shards");
    assert_eq!(
        one_t.iter().map(|t| &t.path).collect::<Vec<_>>(),
        four_t.iter().map(|t| &t.path).collect::<Vec<_>>()
    );
    assert_eq!(one_s.files_parsed, four_s.files_parsed);
    assert_eq!(one_s.errors, four_s.errors);
    let (_again_f, _, _) =
        super::pipeline::parse_files(dir.path(), &rels, runtime(), &caps())
            .await
            .expect("default shards hold");
}

#[tokio::test]
async fn parse_shard_isolation_holds() {
    let dir = fixture(&[("a.rs", "pub fn a() {}\n")]);
    let rels = vec![
        "a.rs".to_string(),
        "missing.rs".to_string(),
    ];
    std::env::set_var("LODESTAR_PARSE_SHARDS", "2");
    let (fragments, _, stats) =
        super::pipeline::parse_files(dir.path(), &rels, runtime(), &caps())
            .await
            .expect("wave succeeds despite missing file");
    std::env::remove_var("LODESTAR_PARSE_SHARDS");
    assert_eq!(fragments.len(), 1);
    assert_eq!(stats.files_parsed, 1);
    assert_eq!(stats.errors.len(), 1);
}
