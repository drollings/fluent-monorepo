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

/// One parse shard: same contract as `ParseUnit` over a disjoint rel
/// subset. Pure and single-threaded by construction — parallelism
/// comes from fanning N shards through one supervised wave, never
/// from threads inside `execute`.
pub struct ParseBatchUnit {
    root: PathBuf,
    files: Vec<String>,
    shard: usize,
    depends: Vec<ArcIntern<str>>,
    provides: Vec<ArcIntern<str>>,
}

impl ParseBatchUnit {
    /// Parse exactly `files` under `root` as shard `shard`.
    #[must_use]
    pub fn new(root: PathBuf, files: Vec<String>, shard: usize) -> Self {
        Self {
            root,
            files,
            shard,
            depends: vec![asset(ASSET_FILES)],
            provides: vec![asset(ASSET_FRAGMENTS), asset(ASSET_SYMBOLS)],
        }
    }

    fn fragments_key(&self) -> String {
        format!("{FRAGMENTS_KEY}.{}", self.shard)
    }

    fn symbols_key(&self) -> String {
        format!("{}.{}", crate::extract::FILE_SYMBOLS_KEY, self.shard)
    }

    fn stats_key(&self) -> String {
        format!("{STATS_KEY}.{}", self.shard)
    }
}

impl WvrWorkUnit for ParseBatchUnit {
    fn name(&self) -> &str {
        // Unique per shard without leaking shard ids into reports:
        // the name lives only in batch events, merged away by the caller.
        // Leak-free static names cannot be unique, so borrow a static
        // per small shard count via a fixed table.
        const NAMES: [&str; 64] = [
            "parse-00", "parse-01", "parse-02", "parse-03", "parse-04", "parse-05", "parse-06",
            "parse-07", "parse-08", "parse-09", "parse-10", "parse-11", "parse-12", "parse-13",
            "parse-14", "parse-15", "parse-16", "parse-17", "parse-18", "parse-19", "parse-20",
            "parse-21", "parse-22", "parse-23", "parse-24", "parse-25", "parse-26", "parse-27",
            "parse-28", "parse-29", "parse-30", "parse-31", "parse-32", "parse-33", "parse-34",
            "parse-35", "parse-36", "parse-37", "parse-38", "parse-39", "parse-40", "parse-41",
            "parse-42", "parse-43", "parse-44", "parse-45", "parse-46", "parse-47", "parse-48",
            "parse-49", "parse-50", "parse-51", "parse-52", "parse-53", "parse-54", "parse-55",
            "parse-56", "parse-57", "parse-58", "parse-59", "parse-60", "parse-61", "parse-62",
            "parse-63",
        ];
        NAMES[self.shard % NAMES.len()]
    }

    fn depends(&self) -> &[ArcIntern<str>] {
        &self.depends
    }

    fn provides(&self) -> &[ArcIntern<str>] {
        &self.provides
    }

    fn execute(&self, ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        let mut stats = PipelineStats::default();
        let mut fragments = Vec::with_capacity(self.files.len());
        let mut tables = Vec::with_capacity(self.files.len());
        let plugins = crate::extract::plugins();
        for rel in &self.files {
            let path = self.root.join(rel);
            match std::fs::read(&path) {
                Ok(bytes) => {
                    fragments.push(Fragment {
                        path: rel.clone(),
                        size_bytes: bytes.len() as u64,
                        hash: common_core::hash::blake3_hex(&bytes),
                    });
                    stats.files_parsed += 1;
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
        ctx.outputs.set(self.fragments_key(), fragments);
        ctx.outputs.set(self.symbols_key(), tables);
        ctx.outputs.set(self.stats_key(), stats);
        Ok(WorkOutput::ok(format!("parsed {count} fragments")))
    }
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

/// Shard count for `parse_files`: cores capped by input size,
/// overridable for tests via `LODESTAR_PARSE_SHARDS`. Throughput
/// knob only — never a quality bar.
fn parse_shard_count(rels_len: usize) -> usize {
    if rels_len == 0 {
        return 1;
    }
    if let Ok(raw) = std::env::var("LODESTAR_PARSE_SHARDS") {
        if let Ok(n) = raw.parse::<usize>() {
            if n >= 1 {
                return n.min(rels_len);
            }
        }
    }
    let cores = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    cores.min(rels_len).max(1)
}

/// Run one parse wave over exactly `rels`: the shared seam the
/// change-gated sync composes instead of re-reading files. Shards
/// deterministically (sorted, chunked), drives one supervised wave of
/// `ParseBatchUnit`s, and merges fragments, symbol tables, and stats
/// in shard order. Single-file and empty inputs behave byte-identically
/// to one shard.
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
    let mut sorted = rels.to_vec();
    sorted.sort();
    let shards = parse_shard_count(sorted.len());
    let chunk = sorted.len().div_ceil(shards).max(1);
    let outputs = fluent_wvr::store::OutputStore::default();
    outputs.set(ROOT_KEY, root.to_path_buf());
    outputs.set(FILES_KEY, sorted.clone());
    let mut units: Vec<Arc<dyn WvrWorkUnit>> = Vec::with_capacity(shards);
    let mut shard_files: Vec<Vec<String>> = Vec::with_capacity(shards);
    for (index, group) in sorted.chunks(chunk).enumerate() {
        shard_files.push(group.to_vec());
        units.push(Arc::new(ParseBatchUnit::new(
            root.to_path_buf(),
            group.to_vec(),
            index,
        )));
    }
    let summary = drive_wave(units, &outputs, rt, caps).await?;
    if let Some(name) = event_names(&summary.failed).into_iter().next() {
        return Err(PipelineError::StageFailed(name));
    }
    if let Some(name) = event_names(&summary.panicked).into_iter().next() {
        return Err(PipelineError::StagePanicked(name));
    }
    if let Some(name) = event_names(&summary.cancelled).into_iter().next() {
        return Err(PipelineError::StageCancelled(name));
    }
    let mut fragments = Vec::with_capacity(sorted.len());
    let mut tables = Vec::new();
    let mut merged = PipelineStats::default();
    for index in 0..shard_files.len() {
        let fkey = format!("{FRAGMENTS_KEY}.{index}");
        let skey = format!("{}.{index}", crate::extract::FILE_SYMBOLS_KEY);
        let tkey = format!("{STATS_KEY}.{index}");
        if let Some(list) = outputs.get::<Vec<Fragment>>(&fkey) {
            fragments.extend((*list).clone());
        }
        if let Some(list) = outputs.get::<Vec<crate::extract::FileSymbols>>(&skey) {
            tables.extend((*list).clone());
        }
        if let Some(stats) = outputs.get::<PipelineStats>(&tkey) {
            merged.files_parsed += stats.files_parsed;
            merged.errors.extend(stats.errors.iter().cloned());
        }
    }
    fragments.sort_by(|a, b| a.path.cmp(&b.path));
    tables.sort_by(|a, b| a.path.cmp(&b.path));
    merged.errors.sort();
    merged.files_seen = sorted.len();
    merged.stages_run = vec!["parse".to_string()];
    outputs.set(FRAGMENTS_KEY, fragments.clone());
    outputs.set(crate::extract::FILE_SYMBOLS_KEY, tables.clone());
    outputs.set(STATS_KEY, merged.clone());
    Ok((fragments, tables, merged))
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
