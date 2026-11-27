//! Change-gated sync: stat-plus-hash gating, one generation marker,
//! purge on delete, eval exclusion at selection, loud failures. Facts
//! only: no fixes, no inference, no summaries in this path (a read
//! never mutates, and freshness never depends on toolchain state).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use fluent_wvr::{CapabilitySet, WvrRuntime};

/// Single schema marker: rotation is a full bump, never per-component
/// vectors (until a corpus proves otherwise).
pub const SCHEMA_VERSION: u32 = 1;
/// Marker file inside the state dir; mismatch refuses reads.
pub const MARKER_FILE: &str = "generation.json";
/// Gating cache: rel path → stat triple plus content hash.
pub const STATES_FILE: &str = "files.json";
/// Per-symbol receipts, one JSON row each (never sidecar twins).
pub const RECEIPTS_FILE: &str = "receipts.jsonl";
/// Fragment manifest: identity triples only, sorted, one row each.
pub const MANIFEST_FILE: &str = "manifest.jsonl";

/// Marker body: the one version over all persisted rows.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Marker {
    /// Schema the state rows were written under.
    pub version: u32,
}

/// Cached stat triple plus content hash for one selected file.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FileState {
    /// File size in bytes at last sync.
    pub size_bytes: u64,
    /// mtime in ns at last sync (fast-path signal, never the verdict).
    pub mtime_ns: u64,
    /// Blake3 hex of the bytes (decides on stat ambiguity).
    pub hash: String,
}

/// Sync inputs: claimed file extensions, without dots.
#[derive(Debug, Clone, Default)]
pub struct SyncConfig {
    /// File extensions to claim, without dots.
    pub extensions: Vec<String>,
}

impl SyncConfig {
    /// Shipped languages: the extraction registry's extensions.
    #[must_use]
    pub fn default_languages() -> Self {
        Self {
            extensions: vec!["rs".to_string(), "py".to_string(), "md".to_string()],
        }
    }
}

/// Sync failure: every variant names the files or the reason, never
/// a silent clean. Missing marker on an empty state dir inits; any
/// other marker problem refuses with the state file list.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SyncError {
    /// Workspace root absent (warn-loud: never an empty report).
    #[error("workspace root missing: {0}")]
    RootMissing(String),
    /// Marker version mismatch, corrupt, or state without a marker.
    #[error(
        "generation marker mismatch in {dir}: expected version {expected}; state files: {files}"
    )]
    MarkerMismatch {
        /// State dir holding the offending marker.
        dir: String,
        /// Version this binary reads.
        expected: u32,
        /// Sorted state-dir file list (hostile-copy forensics).
        files: String,
    },
    /// Claimed files exist but exclusions removed them all.
    #[error("selection empty after exclusions with {claimed} files present ({detail})")]
    EmptySelection {
        /// Files matching claimed extensions before exclusions.
        claimed: usize,
        /// What was excluded (counts plus a sample path).
        detail: String,
    },
    /// State-dir or manifest IO failure.
    #[error("state io failed: {0}")]
    Io(String),
    /// Index build fault (FTS write/DDL or span slicing).
    #[error("index build failed: {0}")]
    Index(String),
    /// The parse wave itself failed.
    #[error("parse stage failed: {0}")]
    Stage(String),
}

impl From<crate::index::IndexError> for SyncError {
    fn from(error: crate::index::IndexError) -> Self {
        Self::Index(error.to_string())
    }
}

impl From<crate::pipeline::PipelineError> for SyncError {
    fn from(error: crate::pipeline::PipelineError) -> Self {
        Self::Stage(error.to_string())
    }
}

/// One discovered file with its stat triple.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovered {
    /// Workspace-relative path (forward slashes).
    pub relative: String,
    /// Size in bytes at selection.
    pub size_bytes: u64,
    /// mtime in ns at selection.
    pub mtime_ns: u64,
}

/// Selection outcome: claimed counts prove nothing was silenced.
#[derive(Debug, Clone, Default)]
pub struct Selection {
    /// Selected files, sorted by path.
    pub files: Vec<Discovered>,
    /// Files matching claimed extensions before exclusions.
    pub claimed: usize,
    /// Selected files dropped by the eval filter.
    pub excluded_eval: usize,
    /// Sample excluded paths (for loud-failure messages).
    pub excluded_sample: Vec<String>,
    /// Non-fatal notices (unconfigured roots warn here).
    pub warnings: Vec<String>,
}

/// Gating verdict: stat match skips, stat drift rehashes, absence purges.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Decision {
    /// Stat triple matches the cache: no work.
    pub unchanged: Vec<String>,
    /// Stat drifted: re-read, rehash, reparse on hash drift.
    pub stale: Vec<String>,
    /// Cached but no longer on disk: purge from every row set.
    pub deleted: Vec<String>,
}

/// What one sync did: counts plus loud notices, never silent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncReport {
    /// Selected files this run.
    pub files_seen: usize,
    /// Skipped by the stat fast path (plus hash-equal touches).
    pub unchanged: usize,
    /// Reparsed (hash drifted).
    pub changed: usize,
    /// Purged (deleted from disk).
    pub deleted: usize,
    /// Non-fatal notices.
    pub warnings: Vec<String>,
}

/// Eval-corpus paths, shared with the bench leak gate: measurement
/// rows never enter the index at selection time.
#[must_use]
pub fn is_eval_excluded(relative: &str) -> bool {
    let normalized = relative.replace('\\', "/");
    normalized.contains("doc/guidance/eval") || normalized.contains("src/guidance/corpora")
}

/// Walk `root` for `extensions`, drop eval paths, stat each keeper.
/// Empty extensions warn (never silently index nothing); a root with
/// claimed files but zero keepers fails (never silently clean).
pub fn select(root: &Path, extensions: &[String]) -> Result<Selection, SyncError> {
    if !root.is_dir() {
        return Err(SyncError::RootMissing(root.display().to_string()));
    }
    if extensions.is_empty() {
        return Ok(Selection {
            warnings: vec![
                "no file extensions configured: nothing selected; configure extensions to index"
                    .to_string(),
            ],
            ..Default::default()
        });
    }
    let exts: Vec<&str> = extensions.iter().map(String::as_str).collect();
    let mut files = Vec::new();
    let mut claimed = 0usize;
    let mut excluded_eval = 0usize;
    let mut excluded_sample = Vec::new();
    let mut skipped_link = 0usize;
    let mut link_sample = String::new();
    common_core::walk::walk_files(root, &exts, |path| {
        let rel = path
            .strip_prefix(root)
            .map(|rel| rel.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        claimed += 1;
        if is_eval_excluded(&rel) {
            excluded_eval += 1;
            if excluded_sample.len() < 5 {
                excluded_sample.push(rel);
            }
            return;
        }
        // Symlinks are never followed: their targets live outside
        // the synced root by construction, and indexing them would
        // hash and serve bytes the workspace does not contain.
        if std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
            skipped_link += 1;
            if link_sample.is_empty() {
                link_sample = rel;
            }
            return;
        }
        if let Ok(meta) = std::fs::metadata(path) {
            files.push(Discovered {
                relative: rel,
                size_bytes: meta.len(),
                mtime_ns: common_core::io::mtime_ns(&meta),
            });
        }
    });
    files.sort_by(|a, b| a.relative.cmp(&b.relative));
    if claimed > 0 && files.is_empty() {
        let sample = excluded_sample.first().cloned().unwrap_or_default();
        return Err(SyncError::EmptySelection {
            claimed,
            detail: format!(
                "excluded {claimed} by eval filter, e.g. {sample}; skipped {skipped_link} symlinks, e.g. {link_sample}",
            ),
        });
    }
    let mut warnings = Vec::new();
    if skipped_link > 0 {
        warnings.push(format!(
            "skipped {skipped_link} symlinked files (never followed), e.g. {link_sample}",
        ));
    }
    Ok(Selection {
        files,
        claimed,
        excluded_eval,
        excluded_sample,
        warnings,
    })
}

/// Stat-plus-hash gate: size+mtime match skips without hashing; any
/// drift re-reads and the content hash decides; cached paths absent
/// from the walk purge.
#[must_use]
pub fn decide(prior: &BTreeMap<String, FileState>, seen: &[(String, u64, u64)]) -> Decision {
    let mut unchanged = Vec::new();
    let mut stale = Vec::new();
    let mut current = HashSet::new();
    for (rel, size, mtime) in seen {
        current.insert(rel.clone());
        match prior.get(rel) {
            Some(state) if state.size_bytes == *size && state.mtime_ns == *mtime => {
                unchanged.push(rel.clone());
            }
            _ => stale.push(rel.clone()),
        }
    }
    let mut deleted: Vec<String> = prior
        .keys()
        .filter(|path| !current.contains(*path))
        .cloned()
        .collect();
    unchanged.sort_unstable();
    stale.sort_unstable();
    deleted.sort_unstable();
    Decision {
        unchanged,
        stale,
        deleted,
    }
}

/// Sorted state-dir file list for refusal messages.
fn state_file_list(state_dir: &Path) -> String {
    let mut names: Vec<String> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(state_dir) {
        for entry in entries.flatten() {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    names.sort_unstable();
    names.join(", ")
}

/// Ensure the state dir exists and the generation marker is live.
/// Dir creation precedes every open, so a fresh tree converges
/// instead of racing itself. Missing marker on an empty state dir
/// inits; anything else refuses with the sorted file list.
pub fn init_state(state_dir: &Path) -> Result<(), SyncError> {
    common_core::io::ensure_dir(state_dir)
        .map_err(|error| SyncError::Io(format!("state dir unreachable: {error}")))?;
    load_or_init_marker(state_dir)
}

/// Load the marker or init it: state without a marker, a corrupt
/// marker, or a version drift all refuse loudly.
fn load_or_init_marker(state_dir: &Path) -> Result<(), SyncError> {
    let path = state_dir.join(MARKER_FILE);
    if path.is_file() {
        let text = std::fs::read_to_string(&path)
            .map_err(|error| SyncError::Io(format!("marker unreadable: {error}")))?;
        let marker: Marker =
            serde_json::from_str(&text).map_err(|_| SyncError::MarkerMismatch {
                dir: state_dir.display().to_string(),
                expected: SCHEMA_VERSION,
                files: state_file_list(state_dir),
            })?;
        if marker.version != SCHEMA_VERSION {
            return Err(SyncError::MarkerMismatch {
                dir: state_dir.display().to_string(),
                expected: SCHEMA_VERSION,
                files: state_file_list(state_dir),
            });
        }
        return Ok(());
    }
    let stale: Vec<String> = [STATES_FILE, MANIFEST_FILE, RECEIPTS_FILE]
        .into_iter()
        .filter(|name| state_dir.join(name).is_file())
        .map(str::to_string)
        .collect();
    if !stale.is_empty() {
        return Err(SyncError::MarkerMismatch {
            dir: state_dir.display().to_string(),
            expected: SCHEMA_VERSION,
            files: state_file_list(state_dir),
        });
    }
    let marker = Marker {
        version: SCHEMA_VERSION,
    };
    let text = serde_json::to_string(&marker).map_err(|error| SyncError::Io(error.to_string()))?;
    common_core::io::write_atomic(&path, text.as_bytes())
        .map_err(|error| SyncError::Io(format!("marker unwritable: {error}")))?;
    Ok(())
}

/// Prior gating cache; absent or corrupt reads as empty (the walk is
/// truth: unknown files reparse, and the manifest merge purges).
fn load_states(state_dir: &Path) -> BTreeMap<String, FileState> {
    let path = state_dir.join(STATES_FILE);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return BTreeMap::new();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

/// Prior manifest rows by path; corrupt lines drop (their files
/// reparse as stale, so nothing serves half a row).
fn load_manifest_rows(manifest: &Path) -> BTreeMap<String, String> {
    let mut rows = BTreeMap::new();
    let Ok(text) = std::fs::read_to_string(manifest) else {
        return rows;
    };
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(row) = serde_json::from_str::<serde_json::Value>(line) {
            if let Some(path) = row.get("path").and_then(serde_json::Value::as_str) {
                rows.insert(path.to_string(), line.to_string());
            }
        }
    }
    rows
}

/// Prior receipt rows by path; same drop-corrupt discipline.
fn load_receipt_rows(state_dir: &Path) -> BTreeMap<String, Vec<String>> {
    let mut rows: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let Ok(text) = std::fs::read_to_string(state_dir.join(RECEIPTS_FILE)) else {
        return rows;
    };
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(row) = serde_json::from_str::<serde_json::Value>(line) {
            if let Some(path) = row.get("path").and_then(serde_json::Value::as_str) {
                rows.entry(path.to_string())
                    .or_default()
                    .push(line.to_string());
            }
        }
    }
    rows
}

/// Receipt kind spelling for the manifest-adjacent row set.
pub(crate) fn receipt_kind(kind: crate::extract::SymbolKind) -> &'static str {
    match kind {
        crate::extract::SymbolKind::Function => "function",
        crate::extract::SymbolKind::Class => "class",
        crate::extract::SymbolKind::Method => "method",
        crate::extract::SymbolKind::Module => "module",
        crate::extract::SymbolKind::Constant => "constant",
        crate::extract::SymbolKind::Section => "section",
    }
}

/// Interface hash over the identifying triple: a signature or span
/// drift moves the hash while the doc hash stays put, which is the
/// exact signal the comment phase compares.
pub(crate) fn interface_hash(
    kind: crate::extract::SymbolKind,
    name: &str,
    start_line: u32,
    end_line: u32,
) -> String {
    common_core::hash::blake3_hex(
        format!("{}\0{name}\0{start_line}\0{end_line}", receipt_kind(kind)).as_bytes(),
    )
}

/// Receipt rows for one file's symbol table: interface hashes over
/// the identifying triple plus doc hashes over the attached prose.
/// Undocumented symbols keep null docs — the comment phase earns
/// hashes per symbol, never per file.
fn receipt_rows(table: &crate::extract::FileSymbols, text: &str) -> Vec<String> {
    let docs = crate::detectors::extract_doc_comments(&table.path, text, &table.symbols);
    let by_symbol = crate::detectors::docs_by_symbol(&docs);
    table
        .symbols
        .iter()
        .map(|symbol| {
            let doc_hash = by_symbol
                .get(&(symbol.name.as_str(), symbol.start_line))
                .map(|doc| crate::detectors::doc_hash(doc));
            serde_json::json!({
                "path": table.path,
                "name": symbol.name,
                "kind": receipt_kind(symbol.kind),
                "interface_hash": interface_hash(
                    symbol.kind,
                    &symbol.name,
                    symbol.start_line,
                    symbol.end_line
                ),
                "doc_hash": doc_hash,
            })
            .to_string()
        })
        .collect()
}

/// Sync `root` into `state_dir` with default languages. Manifest,
/// states, and receipts land in the state dir; every write is atomic
/// (temp plus rename), so concurrent syncs converge without ever
/// serving a half-written row set.
pub async fn run_sync(
    root: &Path,
    state_dir: &Path,
    rt: Arc<dyn WvrRuntime>,
    caps: &CapabilitySet,
) -> Result<SyncReport, SyncError> {
    run_sync_with(root, state_dir, &SyncConfig::default_languages(), rt, caps).await
}

/// Sync with an explicit config (unconfigured roots warn through it).
pub async fn run_sync_with(
    root: &Path,
    state_dir: &Path,
    config: &SyncConfig,
    rt: Arc<dyn WvrRuntime>,
    caps: &CapabilitySet,
) -> Result<SyncReport, SyncError> {
    init_state(state_dir)?;
    let selection = select(root, &config.extensions)?;
    // Warnings short-circuit only when nothing is selected (an
    // advisory skip must never cancel the files that did select).
    if selection.files.is_empty() {
        return Ok(SyncReport {
            warnings: selection.warnings,
            ..Default::default()
        });
    }
    let prior: BTreeMap<String, FileState> = load_states(state_dir);
    let seen: Vec<(String, u64, u64)> = selection
        .files
        .iter()
        .map(|file| (file.relative.clone(), file.size_bytes, file.mtime_ns))
        .collect();
    let mut decision = decide(&prior, &seen);
    // A missing index rebuilds from every seen file: tables for
    // unchanged files exist only when they are (re)parsed, so stale
    // widens to the full set while the report still counts by hash.
    if !state_dir.join(crate::index::INDEX_FILE).exists() && !prior.is_empty() {
        decision.unchanged.clear();
        decision.stale = seen.iter().map(|(rel, _, _)| rel.clone()).collect();
        decision.stale.sort_unstable();
    }
    let manifest_path = state_dir.join(MANIFEST_FILE);
    let prior_manifest = load_manifest_rows(&manifest_path);
    let prior_receipts = load_receipt_rows(state_dir);

    let mut fragments: BTreeMap<String, crate::pipeline::Fragment> = BTreeMap::new();
    let mut fresh_tables: HashMap<String, crate::extract::FileSymbols> = HashMap::new();
    let mut unchanged = 0usize;
    let mut changed = 0usize;
    if !decision.stale.is_empty() {
        let (parsed, tables, _) =
            crate::pipeline::parse_files(root, &decision.stale, rt.clone(), caps).await?;
        for fragment in parsed {
            fragments.insert(fragment.path.clone(), fragment);
        }
        for table in tables {
            fresh_tables.insert(table.path.clone(), table);
        }
    }
    // Graph-aware invalidation: a new or removed call edge changes
    // the related names embedded in the endpoint symbols' defining
    // files, even when those files are byte-identical. Re-parse
    // exactly those files now, so staged syncs converge with fresh
    // builds instead of leaving stale caller names behind.
    let mut stale_set: BTreeSet<String> = decision.stale.iter().cloned().collect();
    // Deletions count: a removed file's old edges still name live
    // fragments, so an empty stale set with pending deletes still
    // invalidates.
    if !decision.stale.is_empty() || !decision.deleted.is_empty() {
        let db_path = state_dir.join(crate::index::INDEX_FILE);
        if db_path.exists() {
            let mut batch: Vec<(String, crate::extract::FileSymbols)> = fresh_tables
                .iter()
                .map(|(path, table)| (path.clone(), table.clone()))
                .collect();
            batch.sort_unstable_by(|left, right| left.0.cmp(&right.0));
            let new_calls = crate::index::normalized_calls(&batch);
            let deleted_set: BTreeSet<String> = decision.deleted.iter().cloned().collect();
            let conn = crate::index::open_readonly(&db_path)?;
            let extra =
                crate::index::edge_affected_files(&conn, &new_calls, &stale_set, &deleted_set)?;
            if !extra.is_empty() {
                let (parsed, tables, _) =
                    crate::pipeline::parse_files(root, &extra, rt, caps).await?;
                for fragment in parsed {
                    fragments.insert(fragment.path.clone(), fragment);
                }
                for table in tables {
                    fresh_tables.insert(table.path.clone(), table);
                }
                for path in &extra {
                    stale_set.insert(path.clone());
                }
                decision.unchanged.retain(|path| !stale_set.contains(path));
                decision.stale = stale_set.iter().cloned().collect();
            }
        }
    }
    let mut manifest_rows: BTreeMap<String, String> = BTreeMap::new();
    let mut receipts: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut states: BTreeMap<String, FileState> = BTreeMap::new();
    let stat_of: HashMap<&str, (u64, u64)> = selection
        .files
        .iter()
        .map(|file| (file.relative.as_str(), (file.size_bytes, file.mtime_ns)))
        .collect();
    for path in &decision.unchanged {
        if let Some(line) = prior_manifest.get(path) {
            manifest_rows.insert(path.clone(), line.clone());
        }
        if let Some(lines) = prior_receipts.get(path) {
            receipts.insert(path.clone(), lines.clone());
        }
        if let Some(state) = prior.get(path) {
            states.insert(path.clone(), state.clone());
        }
    }
    for path in &decision.stale {
        let fragment = fragments
            .get(path)
            .ok_or_else(|| SyncError::Stage(format!("parse wave dropped {path} without a stat")))?;
        let (size, mtime) = stat_of.get(path.as_str()).copied().unwrap_or((0, 0));
        states.insert(
            path.clone(),
            FileState {
                size_bytes: size,
                mtime_ns: mtime,
                hash: fragment.hash.clone(),
            },
        );
        match (prior.get(path), prior_manifest.get(path)) {
            (Some(cached), Some(line)) if cached.hash == fragment.hash => {
                manifest_rows.insert(path.clone(), line.clone());
                if let Some(lines) = prior_receipts.get(path) {
                    receipts.insert(path.clone(), lines.clone());
                }
                unchanged += 1;
            }
            _ => {
                manifest_rows.insert(
                    path.clone(),
                    serde_json::to_string(fragment)
                        .map_err(|error| SyncError::Io(error.to_string()))?,
                );
                match fresh_tables.get(path) {
                    Some(table) => {
                        let text = std::fs::read_to_string(root.join(path)).unwrap_or_default();
                        receipts.insert(path.clone(), receipt_rows(table, &text));
                    }
                    None => {
                        receipts.insert(path.clone(), Vec::new());
                    }
                }
                changed += 1;
            }
        }
    }
    let seen_paths: HashSet<&str> = selection
        .files
        .iter()
        .map(|file| file.relative.as_str())
        .collect();
    let deleted = prior_manifest
        .keys()
        .filter(|path| !seen_paths.contains(path.as_str()))
        .count()
        .max(decision.deleted.len());

    let mut manifest_text = String::new();
    for line in manifest_rows.values() {
        manifest_text.push_str(line);
        manifest_text.push('\n');
    }
    let states_text =
        serde_json::to_string(&states).map_err(|error| SyncError::Io(error.to_string()))?;
    let mut receipts_text = String::new();
    for lines in receipts.values() {
        for line in lines {
            receipts_text.push_str(line);
            receipts_text.push('\n');
        }
    }
    // Commit order: index, manifest, receipts, states last. The
    // states file is the commit marker — files.json current implies
    // every other artifact is current, because all of them are
    // written before it and every write is atomic. A kill anywhere
    // before the commit reconverges on the next run (stale states
    // reparse and regenerate everything); SQLite rolls its own
    // partial index build back, never half-committing.
    // The lexical index follows the same upserts: stale files reindex,
    // purged paths drop, unchanged rows persist untouched.
    let mut index_deletes: Vec<String> = decision.deleted.clone();
    for path in prior_manifest.keys() {
        if !seen_paths.contains(path.as_str()) && !index_deletes.contains(path) {
            index_deletes.push(path.clone());
        }
    }
    index_deletes.sort_unstable();
    let mut upserts = Vec::with_capacity(fresh_tables.len());
    for path in decision.stale.iter().chain(decision.unchanged.iter()) {
        if let Some(table) = fresh_tables.get(path) {
            upserts.push((path.clone(), table.clone()));
        }
    }
    crate::index::build_index(
        &state_dir.join(crate::index::INDEX_FILE),
        root,
        &upserts,
        &index_deletes,
    )?;
    common_core::io::write_atomic(&manifest_path, manifest_text.as_bytes())
        .map_err(|error| SyncError::Io(format!("manifest unwritable: {error}")))?;
    common_core::io::write_atomic(&state_dir.join(RECEIPTS_FILE), receipts_text.as_bytes())
        .map_err(|error| SyncError::Io(format!("receipts unwritable: {error}")))?;
    common_core::io::write_atomic(&state_dir.join(STATES_FILE), states_text.as_bytes())
        .map_err(|error| SyncError::Io(format!("states unwritable: {error}")))?;
    Ok(SyncReport {
        files_seen: selection.files.len(),
        unchanged: unchanged + decision.unchanged.len(),
        changed,
        deleted,
        warnings: selection.warnings,
    })
}

/// State-dir home for a manifest path (test and CLI seam).
#[must_use]
pub fn manifest_in(state_dir: &Path) -> PathBuf {
    state_dir.join(MANIFEST_FILE)
}
