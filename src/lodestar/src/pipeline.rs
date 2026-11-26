//! Staged ingest skeleton: discover → parse → index → resolve →
//! embed → write, supervised as one ordered wave. Stages stay
//! simple by rule (codanna's topology, no second engine); pools,
//! limiters, and caches land only on profiled need (M6), never up
//! front. Resolve/embed are explicit forward-compat stubs for M9/M8:
//! they record their run and pass the set through unchanged.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use fluent_concurrency::batch::{SupervisedBatch, SupervisedBatchSummary};
use fluent_wvr::{CapabilitySet, WorkContext, WorkError, WorkOutput, WvrRuntime, WvrWorkUnit};
use internment::ArcIntern;

/// Asset names: the single vocabulary for stage handoff.
const ASSET_FILES: &str = "files.discovered";
const ASSET_FRAGMENTS: &str = "fragments.parsed";
/// Mirrors the extraction store key: one vocabulary, no mapping table.
const ASSET_SYMBOLS: &str = crate::extract::FILE_SYMBOLS_KEY;
const ASSET_INDEX: &str = "index.built";
const ASSET_GRAPH: &str = "graph.resolved";
const ASSET_VECTORS: &str = "vectors.embedded";

/// Store keys mirror the asset names: one vocabulary, no mapping table.
const FILES_KEY: &str = "files.discovered";
const FRAGMENTS_KEY: &str = "fragments.parsed";
const INDEX_KEY: &str = "index.built";
const ROOT_KEY: &str = "pipeline.root";
const STATS_KEY: &str = "pipeline.stats";

/// One parsed file: identity triple carried between stages.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Fragment {
    /// Workspace-relative path (forward slashes).
    pub path: String,
    /// File size in bytes at parse time.
    pub size_bytes: u64,
    /// Blake3 hex of the file bytes.
    pub hash: String,
}

/// Per-run counters. Failures are per-file stats, never wave
/// failures: one file never blocks another.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PipelineStats {
    /// Files seen by discovery.
    pub files_seen: usize,
    /// Files successfully parsed.
    pub files_parsed: usize,
    /// Per-file errors (unreadable bytes, not wave failures).
    pub errors: Vec<String>,
    /// Stage names in run order (proves the ladder ran).
    pub stages_run: Vec<String>,
}

/// Pipeline failure: registration, stage, panic, or cancellation.
/// A unit that returns `Err` lands in `failed`; only panics and
/// infrastructure errors reach this type from the batch itself.
#[derive(Debug, thiserror::Error)]
pub enum PipelineError {
    /// Unit registration failed (duplicate name, bad asset).
    #[error("registration failed: {0}")]
    Registration(String),
    /// A stage failed permanently.
    #[error("stage failed: {0}")]
    StageFailed(String),
    /// A stage panicked (contained by the supervisor).
    #[error("stage panicked: {0}")]
    StagePanicked(String),
    /// A stage was cancelled (timeout or dependency).
    #[error("stage cancelled: {0}")]
    StageCancelled(String),
    /// The store lost a value every completed stage must write.
    #[error("pipeline store lost a value: {0}")]
    StoreLost(String),
    /// The stage graph cannot advance: missing provider or cycle.
    #[error("unresolved stage dependencies: {0}")]
    Unresolved(String),
}

fn asset(name: &str) -> ArcIntern<str> {
    ArcIntern::from(name)
}

fn record_stage(outputs: &fluent_wvr::store::OutputStore, stage: &str) {
    let mut stats: PipelineStats = outputs
        .get::<PipelineStats>(STATS_KEY)
        .map(|arc| (*arc).clone())
        .unwrap_or_default();
    stats.stages_run.push(stage.to_string());
    outputs.set(STATS_KEY, stats);
}

/// Discover: walk the root for the configured extensions, sorted.
/// Deterministic order keeps every downstream artifact stable.
pub struct DiscoverUnit {
    /// Workspace root to walk.
    pub root: PathBuf,
    /// File extensions to collect, without dots.
    pub extensions: Vec<String>,
    depends: Vec<ArcIntern<str>>,
    provides: Vec<ArcIntern<str>>,
}

impl DiscoverUnit {
    /// Walk `root` for `extensions`.
    #[must_use]
    pub fn new(root: PathBuf, extensions: Vec<String>) -> Self {
        Self {
            root,
            extensions,
            depends: Vec::new(),
            provides: vec![asset(ASSET_FILES)],
        }
    }
}

impl WvrWorkUnit for DiscoverUnit {
    fn name(&self) -> &str {
        "discover"
    }

    fn depends(&self) -> &[ArcIntern<str>] {
        &self.depends
    }

    fn provides(&self) -> &[ArcIntern<str>] {
        &self.provides
    }

    fn execute(&self, ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        let extensions: Vec<&str> = self.extensions.iter().map(String::as_str).collect();
        let mut files: Vec<String> = Vec::new();
        common_core::walk::walk_files(&self.root, &extensions, |path| {
            if let Ok(rel) = path.strip_prefix(&self.root) {
                files.push(rel.to_string_lossy().replace('\\', "/"));
            }
        });
        files.sort();
        let count = files.len();
        ctx.outputs.set(ROOT_KEY, self.root.clone());
        ctx.outputs.set(FILES_KEY, files);
        let mut stats: PipelineStats = ctx
            .outputs
            .get::<PipelineStats>(STATS_KEY)
            .map(|arc| (*arc).clone())
            .unwrap_or_default();
        stats.files_seen = count;
        ctx.outputs.set(STATS_KEY, stats);
        record_stage(&ctx.outputs, self.name());
        Ok(WorkOutput::ok(format!("discovered {count} files")))
    }
}

/// Parse: read every discovered file, hash the bytes, record one
/// fragment each. Unreadable files become error stats, never wave
/// failures — per-file isolation is the invariant.
pub struct ParseUnit {
    depends: Vec<ArcIntern<str>>,
    provides: Vec<ArcIntern<str>>,
}

impl ParseUnit {
    /// Parse whatever discovery recorded.
    #[must_use]
    pub fn new() -> Self {
        Self {
            depends: vec![asset(ASSET_FILES)],
            provides: vec![asset(ASSET_FRAGMENTS), asset(ASSET_SYMBOLS)],
        }
    }
}

impl Default for ParseUnit {
    fn default() -> Self {
        Self::new()
    }
}

impl WvrWorkUnit for ParseUnit {
    fn name(&self) -> &str {
        "parse"
    }

    fn depends(&self) -> &[ArcIntern<str>] {
        &self.depends
    }

    fn provides(&self) -> &[ArcIntern<str>] {
        &self.provides
    }

    fn execute(&self, ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        let root: PathBuf = ctx
            .outputs
            .get::<PathBuf>(ROOT_KEY)
            .map(|arc| (*arc).clone())
            .ok_or_else(|| WorkError::execution_display("parse: no root recorded"))?;
        let files: Vec<String> = ctx
            .outputs
            .get::<Vec<String>>(FILES_KEY)
            .map(|arc| (*arc).clone())
            .ok_or_else(|| WorkError::execution_display("parse: no files recorded"))?;
        let mut stats: PipelineStats = ctx
            .outputs
            .get::<PipelineStats>(STATS_KEY)
            .map(|arc| (*arc).clone())
            .unwrap_or_default();
        let mut fragments = Vec::with_capacity(files.len());
        let mut tables: Vec<crate::extract::FileSymbols> = Vec::with_capacity(files.len());
        let plugins = crate::extract::plugins();
        for rel in &files {
            let path = root.join(rel);
            match std::fs::read(&path) {
                Ok(bytes) => {
                    fragments.push(Fragment {
                        path: rel.clone(),
                        size_bytes: bytes.len() as u64,
                        hash: common_core::hash::blake3_hex(&bytes),
                    });
                    stats.files_parsed += 1;
                    // Best effort per file: unclaimed extensions skip,
                    // unreadable text skips, grammar faults become stats.
                    if let Ok(text) = std::str::from_utf8(&bytes) {
                        match crate::extract::extract_file(&plugins, rel, text) {
                            Ok(Some(table)) => tables.push(table),
                            Ok(None) => {}
                            Err(error) => stats.errors.push(format!("{rel}: extract: {error}")),
                        }
                    }
                }
                Err(error) => {
                    stats.errors.push(format!("{rel}: cannot read: {error}"));
                }
            }
        }
        let count = fragments.len();
        ctx.outputs.set(FRAGMENTS_KEY, fragments);
        ctx.outputs.set(crate::extract::FILE_SYMBOLS_KEY, tables);
        ctx.outputs.set(STATS_KEY, stats);
        record_stage(&ctx.outputs, self.name());
        Ok(WorkOutput::ok(format!("parsed {count} fragments")))
    }
}

/// Index: take parsed fragments into the built index set. Thin by
/// design: the M7 writer hooks in here without rewiring.
pub struct IndexUnit {
    depends: Vec<ArcIntern<str>>,
    provides: Vec<ArcIntern<str>>,
}

impl IndexUnit {
    /// Build the index set from parsed fragments.
    #[must_use]
    pub fn new() -> Self {
        Self {
            depends: vec![asset(ASSET_FRAGMENTS)],
            provides: vec![asset(ASSET_INDEX)],
        }
    }
}

impl Default for IndexUnit {
    fn default() -> Self {
        Self::new()
    }
}

impl WvrWorkUnit for IndexUnit {
    fn name(&self) -> &str {
        "index"
    }

    fn depends(&self) -> &[ArcIntern<str>] {
        &self.depends
    }

    fn provides(&self) -> &[ArcIntern<str>] {
        &self.provides
    }

    fn execute(&self, ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        let fragments: Vec<Fragment> = ctx
            .outputs
            .get::<Vec<Fragment>>(FRAGMENTS_KEY)
            .map(|arc| (*arc).clone())
            .ok_or_else(|| WorkError::execution_display("index: no fragments recorded"))?;
        let count = fragments.len();
        ctx.outputs.set(INDEX_KEY, fragments);
        record_stage(&ctx.outputs, self.name());
        Ok(WorkOutput::ok(format!("indexed {count} fragments")))
    }
}

/// Resolve: forward-compatibility stub for the M9 graph stage.
/// Records its run and passes the set through unchanged.
pub struct ResolveUnit {
    depends: Vec<ArcIntern<str>>,
    provides: Vec<ArcIntern<str>>,
}

impl ResolveUnit {
    /// Resolve pass-through (graph edges land in M9).
    #[must_use]
    pub fn new() -> Self {
        Self {
            depends: vec![asset(ASSET_INDEX)],
            provides: vec![asset(ASSET_GRAPH)],
        }
    }
}

impl Default for ResolveUnit {
    fn default() -> Self {
        Self::new()
    }
}

impl WvrWorkUnit for ResolveUnit {
    fn name(&self) -> &str {
        "resolve"
    }

    fn depends(&self) -> &[ArcIntern<str>] {
        &self.depends
    }

    fn provides(&self) -> &[ArcIntern<str>] {
        &self.provides
    }

    fn execute(&self, ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        record_stage(&ctx.outputs, self.name());
        Ok(WorkOutput::ok("resolve: passthrough (graph lands in M9)"))
    }
}

/// Embed: forward-compatibility stub for the M8 vector stage.
/// Records its run and passes the set through unchanged.
pub struct EmbedUnit {
    depends: Vec<ArcIntern<str>>,
    provides: Vec<ArcIntern<str>>,
}

impl EmbedUnit {
    /// Embed pass-through (vectors land in M8).
    #[must_use]
    pub fn new() -> Self {
        Self {
            depends: vec![asset(ASSET_GRAPH)],
            provides: vec![asset(ASSET_VECTORS)],
        }
    }
}

impl Default for EmbedUnit {
    fn default() -> Self {
        Self::new()
    }
}

impl WvrWorkUnit for EmbedUnit {
    fn name(&self) -> &str {
        "embed"
    }

    fn depends(&self) -> &[ArcIntern<str>] {
        &self.depends
    }

    fn provides(&self) -> &[ArcIntern<str>] {
        &self.provides
    }

    fn execute(&self, ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        record_stage(&ctx.outputs, self.name());
        Ok(WorkOutput::ok("embed: passthrough (vectors land in M8)"))
    }
}

/// Write: render the built index as one JSONL manifest row per
/// fragment, in store order (discovery-sorted, so deterministic).
pub struct WriteUnit {
    /// Manifest file to write (parent dirs created).
    pub out: PathBuf,
    depends: Vec<ArcIntern<str>>,
    provides: Vec<ArcIntern<str>>,
}

impl WriteUnit {
    /// Write the manifest to `out`.
    #[must_use]
    pub fn new(out: PathBuf) -> Self {
        Self {
            out,
            depends: vec![asset(ASSET_VECTORS)],
            provides: Vec::new(),
        }
    }
}

impl WvrWorkUnit for WriteUnit {
    fn name(&self) -> &str {
        "write"
    }

    fn depends(&self) -> &[ArcIntern<str>] {
        &self.depends
    }

    fn provides(&self) -> &[ArcIntern<str>] {
        &self.provides
    }

    fn execute(&self, ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        let fragments: Vec<Fragment> = ctx
            .outputs
            .get::<Vec<Fragment>>(INDEX_KEY)
            .map(|arc| (*arc).clone())
            .ok_or_else(|| WorkError::execution_display("write: no index recorded"))?;
        if let Some(parent) = self.out.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(WorkError::execution_display)?;
            }
        }
        let mut text = String::new();
        for fragment in &fragments {
            let row = serde_json::to_string(fragment).map_err(WorkError::execution_display)?;
            text.push_str(&row);
            text.push('\n');
        }
        std::fs::write(&self.out, text).map_err(WorkError::execution_display)?;
        record_stage(&ctx.outputs, self.name());
        Ok(WorkOutput::ok(format!("wrote {} rows", fragments.len())))
    }
}

/// Drive one wave (dependency-free set) through a single supervised
/// batch sharing one output store: the single execution path for
/// every wave (M19 watch and M21 fix compose this, never a second
/// driver). Ready order is the caller's responsibility — callers
/// that need ordering compose [`run_stages`].
pub async fn drive_wave(
    units: Vec<Arc<dyn WvrWorkUnit>>,
    outputs: &fluent_wvr::store::OutputStore,
    rt: Arc<dyn WvrRuntime>,
    caps: &CapabilitySet,
) -> Result<SupervisedBatchSummary, PipelineError> {
    let mut batch = SupervisedBatch::new(rt.clone(), caps.clone());
    for unit in units {
        let timeout = unit.default_timeout();
        let store = outputs.clone();
        let ctx = WorkContext::for_unit_in_batch(&rt, caps, move |ctx| {
            ctx.outputs = store;
            ctx.timeout = timeout;
        });
        batch
            .register_work_unit_with_context(unit, ctx)
            .map_err(|e| PipelineError::Registration(e.to_string()))?;
    }
    Ok(batch.await)
}

/// Run units in dependency order: build the stage graph, fire each
/// ready wave through one supervised batch, stop at the first
/// failed, panicked, or cancelled wave. Later waves never spawn, so
/// a broken provider cannot leak half-built facts downstream: the
/// wave boundary — not in-batch cancellation — is the ordering
/// guarantee (the batch spawns every registered unit up front).
pub async fn run_stages(
    units: Vec<Arc<dyn WvrWorkUnit>>,
    outputs: &fluent_wvr::store::OutputStore,
    rt: Arc<dyn WvrRuntime>,
    caps: &CapabilitySet,
) -> Result<(), PipelineError> {
    use fluent_dag::dep_graph::DependencyGraph;
    use std::collections::{HashMap, HashSet};

    let mut graph: DependencyGraph<String> = DependencyGraph::new();
    let mut by_name: HashMap<String, Arc<dyn WvrWorkUnit>> = HashMap::new();
    for unit in units {
        let name = unit.name().to_string();
        let deps: Vec<String> = unit
            .depends()
            .iter()
            .map(std::string::ToString::to_string)
            .collect();
        let provides: Vec<String> = unit
            .provides()
            .iter()
            .map(std::string::ToString::to_string)
            .collect();
        graph
            .register(&name, &deps, &provides)
            .map_err(|e| PipelineError::Registration(e.to_string()))?;
        by_name.insert(name, unit);
    }
    let mut satisfied: HashSet<String> = HashSet::new();
    let mut remaining: HashSet<String> = by_name.keys().cloned().collect();
    while !remaining.is_empty() {
        let mut wave: Vec<String> = graph
            .ready_nodes(&satisfied)
            .into_iter()
            .filter(|name| remaining.contains(name))
            .collect();
        wave.sort();
        if wave.is_empty() {
            let missing: Vec<String> = graph.unresolved_deps().into_iter().collect();
            if !missing.is_empty() {
                return Err(PipelineError::Unresolved(format!(
                    "no provider for {missing:?}"
                )));
            }
            return Err(PipelineError::Unresolved(
                "circular stage dependencies".to_string(),
            ));
        }
        let batch: Vec<Arc<dyn WvrWorkUnit>> = wave
            .iter()
            .map(|name| by_name.remove(name).expect("wave names are remaining"))
            .collect();
        let summary = drive_wave(batch, outputs, rt.clone(), caps).await?;
        if let Some(name) = event_names(&summary.failed).into_iter().next() {
            return Err(PipelineError::StageFailed(name));
        }
        if let Some(name) = event_names(&summary.panicked).into_iter().next() {
            return Err(PipelineError::StagePanicked(name));
        }
        if let Some(name) = event_names(&summary.cancelled).into_iter().next() {
            return Err(PipelineError::StageCancelled(name));
        }
        for name in &wave {
            remaining.remove(name);
            if let Some(provided) = graph.provides_of(name) {
                satisfied.extend(provided.iter().cloned());
            }
        }
    }
    Ok(())
}

fn event_names(events: &[fluent_concurrency::batch::SupervisedBatchEvent]) -> Vec<String> {
    events
        .iter()
        .map(|event| match event {
            fluent_concurrency::batch::SupervisedBatchEvent::Completed { name, .. }
            | fluent_concurrency::batch::SupervisedBatchEvent::Failed { name, .. }
            | fluent_concurrency::batch::SupervisedBatchEvent::Panicked { name, .. }
            | fluent_concurrency::batch::SupervisedBatchEvent::Cancelled { name, .. } => {
                name.to_string()
            }
        })
        .collect()
}

/// Run one parse wave over exactly `rels`: the shared seam the
/// change-gated sync composes instead of re-reading files. Seeds the
/// store, drives a single supervised wave, and returns fragments,
/// symbol tables, and stats together.
pub async fn parse_files(
    root: &Path,
    rels: &[String],
    rt: Arc<dyn WvrRuntime>,
    caps: &CapabilitySet,
) -> Result<
    (
        Vec<Fragment>,
        Vec<crate::extract::FileSymbols>,
        PipelineStats,
    ),
    PipelineError,
> {
    let outputs = fluent_wvr::store::OutputStore::default();
    outputs.set(ROOT_KEY, root.to_path_buf());
    outputs.set(FILES_KEY, rels.to_vec());
    let unit: Arc<dyn WvrWorkUnit> = Arc::new(ParseUnit::new());
    let summary = drive_wave(vec![unit], &outputs, rt, caps).await?;
    if let Some(name) = event_names(&summary.failed).into_iter().next() {
        return Err(PipelineError::StageFailed(name));
    }
    if let Some(name) = event_names(&summary.panicked).into_iter().next() {
        return Err(PipelineError::StagePanicked(name));
    }
    if let Some(name) = event_names(&summary.cancelled).into_iter().next() {
        return Err(PipelineError::StageCancelled(name));
    }
    let fragments: Vec<Fragment> = outputs
        .get::<Vec<Fragment>>(FRAGMENTS_KEY)
        .map(|arc| (*arc).clone())
        .ok_or_else(|| PipelineError::StoreLost(FRAGMENTS_KEY.to_string()))?;
    let tables: Vec<crate::extract::FileSymbols> = outputs
        .get::<Vec<crate::extract::FileSymbols>>(crate::extract::FILE_SYMBOLS_KEY)
        .map(|arc| (*arc).clone())
        .ok_or_else(|| PipelineError::StoreLost(crate::extract::FILE_SYMBOLS_KEY.to_string()))?;
    let stats: PipelineStats = outputs
        .get::<PipelineStats>(STATS_KEY)
        .map(|arc| (*arc).clone())
        .ok_or_else(|| PipelineError::StoreLost(STATS_KEY.to_string()))?;
    Ok((fragments, tables, stats))
}

/// Run the full discover → write wave over `root`, writing the
/// manifest to `out`. Fails on any failed, panicked, or cancelled
/// stage; per-file problems stay in `stats.errors`.
pub async fn run_pipeline(
    root: &Path,
    out: &Path,
    rt: Arc<dyn WvrRuntime>,
    caps: &CapabilitySet,
) -> Result<PipelineStats, PipelineError> {
    let outputs = fluent_wvr::store::OutputStore::default();
    let units: Vec<Arc<dyn WvrWorkUnit>> = vec![
        Arc::new(DiscoverUnit::new(
            root.to_path_buf(),
            vec!["rs".to_string(), "py".to_string()],
        )),
        Arc::new(ParseUnit::new()),
        Arc::new(IndexUnit::new()),
        Arc::new(ResolveUnit::new()),
        Arc::new(EmbedUnit::new()),
        Arc::new(WriteUnit::new(out.to_path_buf())),
    ];
    run_stages(units, &outputs, rt, caps).await?;
    outputs
        .get::<PipelineStats>(STATS_KEY)
        .map(|arc| (*arc).clone())
        .ok_or_else(|| PipelineError::StoreLost(STATS_KEY.to_string()))
}
