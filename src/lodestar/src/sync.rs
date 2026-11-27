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
/// Audit cursor file: rotating sampler position, tiny JSON.
pub const AUDIT_FILE: &str = "audit.json";
/// Query-hit log: serving telemetry appends `{"path"}` rows; the sync
/// audit rehashes every listed file that is otherwise unchanged.
pub const QUERY_HITS_FILE: &str = "query_hits.jsonl";
/// Capped hot-file set: bounds the per-sync rehash cost while keeping
/// hot-file protection. Operational bound, not a quality bar.
pub const QUERY_HITS_CAP: usize = 128;
/// Files rehashed per sync beyond the query-hit set: bounds the
/// no-op cost while the cursor walks the sample over the corpus.
pub const AUDIT_SAMPLE: usize = 8;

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
    /// Fragment rows dropped plus landed (the receipt-driven
    /// reindex bar reads this, not file counts).
    pub fragments_rewritten: usize,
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
    decide_with_quantum(prior, seen, 0)
}

/// Filesystem timestamp granularity probe file, cached beside the
/// marker: one tiny JSON write on init, zero per-file syscalls after.
pub const GRANULARITY_FILE: &str = "granularity.json";

/// Measure (or load the cached) timestamp quantum in ns: the smallest
/// power-of-ten multiple the filesystem round-trips. Never fails —
/// unmeasurable reads as 1 ns (exact), so callers stay byte-identical.
#[must_use]
pub fn probe_granularity(state_dir: &Path) -> u64 {
    let path = state_dir.join(GRANULARITY_FILE);
    if let Ok(text) = std::fs::read_to_string(&path) {
        if let Ok(row) = serde_json::from_str::<serde_json::Value>(&text) {
            if let Some(q) = row.get("quantum_ns").and_then(serde_json::Value::as_u64) {
                if matches!(q, 1 | 1_000 | 1_000_000 | 2_000_000_000) {
                    return q;
                }
            }
        }
    }
    let quantum = measure_granularity(state_dir);
    let text = serde_json::json!({"quantum_ns": quantum}).to_string();
    let _ = common_core::io::write_atomic(&path, text.as_bytes());
    quantum
}

fn measure_granularity(state_dir: &Path) -> u64 {
    let probe = state_dir.join(".granularity_probe");
    if std::fs::write(&probe, b"probe").is_err() {
        return 1;
    }
    let base = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::new(1_700_000_000, 1);
    let observed = (|| {
        std::fs::File::options()
            .write(true)
            .open(&probe)
            .ok()?
            .set_modified(base)
            .ok()?;
        let meta = std::fs::metadata(&probe).ok()?;
        Some(common_core::io::mtime_ns(&meta))
    })();
    let _ = std::fs::remove_file(&probe);
    let Some(ns) = observed else {
        return 1;
    };
    let frac = ns % 1_000_000_000;
    if frac == 1 {
        1
    } else if frac % 1_000_000 == 0 {
        1_000_000
    } else if frac % 1_000 == 0 {
        1_000
    } else {
        1
    }
}

/// Quantum-aware gate: size drift is always stale; mtime drift within
/// the probed quantum is ambiguous (hash decides, as today) and drift
/// beyond it is stale (as today). Quantum 0 reproduces exact matching,
/// so existing callers behave byte-identically; the sampled audit stays
/// the backstop either way.
#[must_use]
pub fn decide_with_quantum(
    prior: &BTreeMap<String, FileState>,
    seen: &[(String, u64, u64)],
    quantum_ns: u64,
) -> Decision {
    let mut unchanged = Vec::new();
    let mut stale = Vec::new();
    let mut current = HashSet::new();
    for (rel, size, mtime) in seen {
        current.insert(rel.clone());
        match prior.get(rel) {
            Some(state) if state.size_bytes == *size && state.mtime_ns == *mtime => {
                unchanged.push(rel.clone());
            }
            Some(state) if state.size_bytes == *size => {
                // Size matches but mtime drifted: within or beyond the
                // quantum the hash decides, so both land stale. The
                // quantum only documents how much drift is clock noise
                // versus real change; the audit stays the backstop.
                let _ = (quantum_ns, state.mtime_ns, *mtime);
                stale.push(rel.clone());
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

/// Sampler seed: fixes the audit order across processes and runs.
const AUDIT_SEED: u64 = 0x51F5_AD9E_2C3B_4807;

/// Order key for one path: the shared fnv home, never a second
/// hasher. Seeded so the walk order is fixed but not alphabetical
/// (an adversary gaming mtime would otherwise know the sample).
fn audit_key(path: &str) -> u64 {
    let mut key = Vec::with_capacity(8 + path.len());
    key.extend_from_slice(&AUDIT_SEED.to_le_bytes());
    key.extend_from_slice(path.as_bytes());
    common_core::hash::fnv1a64(&key)
}

/// Deterministic rotating sample over a sorted unchanged set: paths
/// ordered once by the seeded key, window `[cursor*count, ...)` with
/// wraparound. Same cursor and set always yields the same sample;
/// successive cursors walk the corpus instead of guarding a subset.
#[must_use]
pub(crate) fn audit_selection(sorted: &[String], cursor: u64, count: usize) -> Vec<String> {
    if sorted.is_empty() || count == 0 {
        return Vec::new();
    }
    let mut ordered = sorted.to_vec();
    ordered.sort_by_key(|path| audit_key(path));
    let start = (cursor as usize).wrapping_mul(count) % ordered.len();
    (0..count.min(ordered.len()))
        .map(|index| ordered[(start + index) % ordered.len()].clone())
        .collect()
}

/// Audit cursor persisted across syncs; absent or corrupt reads as
/// zero (the walk is truth: rotation restarts, nothing is trusted).
fn load_audit_cursor(state_dir: &Path) -> u64 {
    std::fs::read_to_string(state_dir.join(AUDIT_FILE))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|row| row.get("cursor").and_then(serde_json::Value::as_u64))
        .unwrap_or(0)
}

/// Persist the advanced cursor: one tiny atomic write per sync, the
/// only write a clean no-op performs.
fn save_audit_cursor(state_dir: &Path, cursor: u64) -> Result<(), SyncError> {
    let text = serde_json::to_string(&serde_json::json!({"cursor": cursor}))
        .map_err(|error| SyncError::Io(error.to_string()))?;
    common_core::io::write_atomic(&state_dir.join(AUDIT_FILE), text.as_bytes())
        .map_err(|error| SyncError::Io(format!("audit unwritable: {error}")))?;
    Ok(())
}

/// Files the serving layer saw since the last sync: JSON `{"path"}`
/// rows, plain paths tolerated. Absent or corrupt reads as empty —
/// the sampled audit still walks, so telemetry loss degrades to
/// slower detection, never to trusted staleness.
pub(crate) fn load_query_hits(state_dir: &Path) -> BTreeSet<String> {
    let Ok(text) = std::fs::read_to_string(state_dir.join(QUERY_HITS_FILE)) else {
        return BTreeSet::new();
    };
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() {
                return None;
            }
            if let Ok(row) = serde_json::from_str::<serde_json::Value>(line) {
                row.get("path")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string)
            } else {
                Some(line.to_string())
            }
        })
        .collect()
}

/// Record one served file for the next sync audit: append-only
/// telemetry, never read on the query path. The sync rehashes every
/// listed file that is otherwise unchanged, so hot files cannot rot
/// between sample rotations.
pub fn record_query_hit(state_dir: &Path, path: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(state_dir.join(QUERY_HITS_FILE))?;
    writeln!(file, "{}", serde_json::json!({"path": path}))?;
    drop(file);
    compact_query_hits_if_large(state_dir);
    Ok(())
}

/// Deterministic cap over a hot-file set: order by the seeded audit
/// key, keep the first entries. Reuses the one hasher, never a second.
#[must_use]
pub(crate) fn capped_query_hits(hits: BTreeSet<String>) -> BTreeSet<String> {
    if hits.len() <= QUERY_HITS_CAP {
        return hits;
    }
    let mut ordered: Vec<String> = hits.into_iter().collect();
    ordered.sort_by_key(|path| audit_key(path));
    ordered.truncate(QUERY_HITS_CAP);
    ordered.into_iter().collect()
}

/// Compact the telemetry file when it grows past twice the cap:
/// dedup, cap deterministically, rewrite atomically. Keeps serving
/// cheap while protection stays load-independent.
fn compact_query_hits_if_large(state_dir: &Path) {
    let path = state_dir.join(QUERY_HITS_FILE);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    if lines.len() <= QUERY_HITS_CAP * 2 {
        return;
    }
    let mut hits = BTreeSet::new();
    for line in lines {
        if let Ok(row) = serde_json::from_str::<serde_json::Value>(line) {
            if let Some(hit) = row.get("path").and_then(serde_json::Value::as_str) {
                hits.insert(hit.to_string());
                continue;
            }
        }
        hits.insert(line.trim().to_string());
    }
    let capped = capped_query_hits(hits);
    let mut out = String::new();
    for hit in &capped {
        out.push_str(&serde_json::json!({"path": hit}).to_string());
        out.push('\n');
    }
    let _ = common_core::io::write_atomic(&path, out.as_bytes());
}

/// Consume-and-clear the telemetry after a successful sync: hits
/// protect exactly the next sync, then expire unless re-served.
/// Atomic empty write, same primitive the state files compose.
pub(crate) fn clear_query_hits(state_dir: &Path) -> Result<(), SyncError> {
    let path = state_dir.join(QUERY_HITS_FILE);
    if !path.is_file() {
        return Ok(());
    }
    common_core::io::write_atomic(&path, b"")
        .map_err(|error| SyncError::Io(format!("hits unwritable: {error}")))?;
    Ok(())
}

/// Write state bytes only on change: a converged sync rewrites
/// nothing, keeping the no-op sweep at walk-plus-audit cost. Returns
/// whether the file landed.
fn write_if_changed(path: &Path, bytes: &[u8]) -> Result<bool, SyncError> {
    if std::fs::read(path).is_ok_and(|current| current.as_slice() == bytes) {
        return Ok(false);
    }
    common_core::io::write_atomic(path, bytes)
        .map_err(|error| SyncError::Io(format!("{} unwritable: {error}", path.display())))?;
    Ok(true)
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
    load_or_init_marker(state_dir)?;
    let _ = probe_granularity(state_dir);
    Ok(())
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

/// One symbol's receipt-grade hashes: identity, prose, and bytes.
/// All three must match the prior row for a fragment to keep its
/// rows untouched — a span move, doc edit, or body edit each flip
/// exactly one of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SymbolHashes {
    /// Workspace-relative owning file.
    pub path: String,
    /// Symbol name.
    pub name: String,
    /// Interface hash (kind, name, span).
    pub interface_hash: String,
    /// Doc hash (`None` when undocumented).
    pub doc_hash: Option<String>,
    /// Content hash (span text).
    pub content_hash: String,
}

/// Receipt-grade hashes for one file's symbol table: the single
/// home for the triple, so receipts and the skip set below can
/// never disagree about what identifies a symbol.
pub(crate) fn symbol_hashes(table: &crate::extract::FileSymbols, text: &str) -> Vec<SymbolHashes> {
    let docs = crate::detectors::extract_doc_comments(&table.path, text, &table.symbols);
    let by_symbol = crate::detectors::docs_by_symbol(&docs);
    table
        .symbols
        .iter()
        .map(|symbol| SymbolHashes {
            path: table.path.clone(),
            name: symbol.name.clone(),
            interface_hash: interface_hash(
                symbol.kind,
                &symbol.name,
                symbol.start_line,
                symbol.end_line,
            ),
            doc_hash: by_symbol
                .get(&(symbol.name.as_str(), symbol.start_line))
                .map(|doc| crate::detectors::doc_hash(doc)),
            content_hash: common_core::hash::blake3_hex(
                crate::index::span_text(text, symbol.start_line, symbol.end_line).as_bytes(),
            ),
        })
        .collect()
}

/// Interface hash over the identifying triple, spelled by kind
/// name: the same bytes [`interface_hash`] hashes, for callers
/// holding the kind as stored text (index rows) instead of the
/// enum. Unknown kinds hash nothing — the caller falls back to
/// the context-free prompt, never a guessed hash.
#[must_use]
pub fn interface_hash_for(
    kind: &str,
    name: &str,
    start_line: u32,
    end_line: u32,
) -> Option<String> {
    match kind {
        "function" | "class" | "method" | "module" | "constant" | "section" => {
            Some(common_core::hash::blake3_hex(
                format!("{kind}\0{name}\0{start_line}\0{end_line}").as_bytes(),
            ))
        }
        _ => None,
    }
}

/// Recorded receipt hashes for one symbol: every stored
/// `(interface hash, doc hash)` row for `(path, name)` in
/// state-dir order. Absent or corrupt state reads as empty — the
/// live tree is truth, and missing rows simply earn no excerpts.
#[must_use]
pub fn recorded_receipts(
    state_dir: &Path,
    path: &str,
    name: &str,
) -> Vec<(String, Option<String>)> {
    load_recorded_receipts(state_dir)
        .get(&(path.to_string(), name.to_string()))
        .cloned()
        .unwrap_or_default()
}

/// Every recorded receipt row, keyed by `(path, name)`: one file
/// read for the whole sync-state, shared by per-symbol lookups.
/// Same drop-corrupt discipline as the manifest loader.
#[must_use]
pub fn load_recorded_receipts(state_dir: &Path) -> RecordedReceipts {
    let mut out: RecordedReceipts = BTreeMap::new();
    let Ok(text) = std::fs::read_to_string(state_dir.join(RECEIPTS_FILE)) else {
        return out;
    };
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(row) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let parsed = (
            row.get("path").and_then(serde_json::Value::as_str),
            row.get("name").and_then(serde_json::Value::as_str),
            row.get("interface_hash")
                .and_then(serde_json::Value::as_str),
        );
        if let (Some(path), Some(name), Some(interface)) = parsed {
            let doc = row.get("doc_hash").and_then(|value| {
                if value.is_null() {
                    None
                } else {
                    value.as_str().map(str::to_string)
                }
            });
            out.entry((path.to_string(), name.to_string()))
                .or_default()
                .push((interface.to_string(), doc));
        }
    }
    out
}

/// Receipt rows for one file's symbol table: interface hashes over
/// the identifying triple plus doc and content hashes over the
/// attached prose and span text. Undocumented symbols keep null docs —
/// the comment phase earns hashes per symbol, never per file.
pub(crate) fn receipt_rows(table: &crate::extract::FileSymbols, text: &str) -> Vec<String> {
    symbol_hashes(table, text)
        .into_iter()
        .zip(table.symbols.iter())
        .map(|(hashes, symbol)| {
            serde_json::json!({
                "path": hashes.path,
                "name": hashes.name,
                "kind": receipt_kind(symbol.kind),
                "interface_hash": hashes.interface_hash,
                "doc_hash": hashes.doc_hash,
                "content_hash": hashes.content_hash,
            })
            .to_string()
        })
        .collect()
}

/// One stored receipt row, parsed: the three hashes a fragment
/// rewrite is conditioned on. Missing content hashes (older
/// receipts) stay `None` and always re-derive.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PriorRow {
    interface: String,
    doc: Option<String>,
    content: Option<String>,
}

/// Recorded receipt rows keyed by `(path, name)`: the whole
/// receipts file in one map. One file read per sync-state, shared
/// by per-symbol lookups — never a read per row.
pub type RecordedReceipts = BTreeMap<(String, String), Vec<(String, Option<String>)>>;

/// Symbols whose stored rows are already current: every receipt hash
/// matches the fresh extraction, the file carries no changed edges,
/// and the index itself exists. Anything else re-derives. Prior rows
/// without a content hash (older receipts) never match — a missing
/// signal rewrites, never trusts.
pub(crate) fn unchanged_symbols(
    prior_lines: &[String],
    fresh: &[SymbolHashes],
    extra: &BTreeSet<String>,
    index_missing: bool,
) -> BTreeSet<(String, String)> {
    if index_missing {
        return BTreeSet::new();
    }
    let mut prior: BTreeMap<(String, String), PriorRow> = BTreeMap::new();
    for line in prior_lines {
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(row) = serde_json::from_str::<serde_json::Value>(line) {
            let parsed = (
                row.get("path").and_then(serde_json::Value::as_str),
                row.get("name").and_then(serde_json::Value::as_str),
                row.get("interface_hash")
                    .and_then(serde_json::Value::as_str),
            );
            if let (Some(path), Some(name), Some(interface)) = parsed {
                prior.insert(
                    (path.to_string(), name.to_string()),
                    PriorRow {
                        interface: interface.to_string(),
                        doc: row.get("doc_hash").and_then(|value| {
                            if value.is_null() {
                                None
                            } else {
                                value.as_str().map(str::to_string)
                            }
                        }),
                        content: row
                            .get("content_hash")
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_string),
                    },
                );
            }
        }
    }
    fresh
        .iter()
        .filter(|hashes| {
            !extra.contains(&hashes.path)
                && prior.get(&(hashes.path.clone(), hashes.name.clone()))
                    == Some(&PriorRow {
                        interface: hashes.interface_hash.clone(),
                        doc: hashes.doc_hash.clone(),
                        content: Some(hashes.content_hash.clone()),
                    })
        })
        .map(|hashes| (hashes.path.clone(), hashes.name.clone()))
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
    // Sampled audit: stat-gated files are trusted only until a rehash
    // says otherwise. The rotating sample plus every query-hit file
    // rehash each sync; a mismatch fails the file back to the hash
    // path. The cursor advances every sync so the sample walks the
    // corpus instead of guarding a fixed subset.
    let audit_cursor = load_audit_cursor(state_dir);
    {
        let unchanged_set: BTreeSet<String> = decision.unchanged.iter().cloned().collect();
        let mut audited: BTreeSet<String> =
            audit_selection(&decision.unchanged, audit_cursor, AUDIT_SAMPLE)
                .into_iter()
                .collect();
        let hits = capped_query_hits(load_query_hits(state_dir));
        audited.extend(hits.intersection(&unchanged_set).cloned());
        let mut caught = Vec::new();
        for path in &audited {
            let matches = std::fs::read(root.join(path))
                .ok()
                .map(|bytes| common_core::hash::blake3_hex(&bytes))
                .is_some_and(|hash| prior.get(path).is_some_and(|state| state.hash == hash));
            if !matches {
                caught.push(path.clone());
            }
        }
        if !caught.is_empty() {
            let caught_set: BTreeSet<String> = caught.iter().cloned().collect();
            decision.unchanged.retain(|path| !caught_set.contains(path));
            for path in caught {
                if !decision.stale.contains(&path) {
                    decision.stale.push(path);
                }
            }
            decision.stale.sort_unstable();
        }
    }
    save_audit_cursor(state_dir, audit_cursor.wrapping_add(1))?;
    let manifest_path = state_dir.join(MANIFEST_FILE);
    // Clean no-op: nothing parsed, nothing purged, audit caught
    // nothing, and the manifest holds no orphan rows. Manifest,
    // receipts, and states carry over verbatim, so the receipt parse,
    // text rebuilds, and the index open are pure overhead — skipped.
    // Cost is the walk plus the audit sample. The orphan tripwire
    // is a line count, never a parse: the writer emits one row per
    // file, so a count mismatch (deletes, kills, stray rows) falls
    // through to the full path, which purges and rebuilds. An
    // exact-count substitution via manual tampering would not trip
    // it — the state dir is trusted local, and the marker version
    // still guards schema drift.
    if decision.stale.is_empty() && decision.deleted.is_empty() {
        let manifest_rows = std::fs::read_to_string(&manifest_path).map_or(usize::MAX, |text| {
            text.lines().filter(|line| !line.trim().is_empty()).count()
        });
        if manifest_rows == selection.files.len() {
            clear_query_hits(state_dir)?;
            return Ok(SyncReport {
                files_seen: selection.files.len(),
                unchanged: decision.unchanged.len(),
                changed: 0,
                deleted: 0,
                warnings: selection.warnings,
                fragments_rewritten: 0,
            });
        }
    }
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
    // Files pulled in by edge invalidation: their embedded related
    // names may have changed even when every receipt hash matches,
    // so the fragment skip set below never covers them.
    let mut edge_touched: BTreeSet<String> = BTreeSet::new();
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
            // Caller-attached gate: batches without caller-attached
            // calls and without deletions cannot move embedded names,
            // so skip the edge scan entirely. Deletions still scan:
            // a removed file's old edges name live fragments.
            let has_caller_calls = new_calls.iter().any(|call| call.caller.is_some());
            if has_caller_calls || !decision.deleted.is_empty() {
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
                    edge_touched.extend(extra.iter().cloned());
                    decision.unchanged.retain(|path| !stale_set.contains(path));
                    decision.stale = stale_set.iter().cloned().collect();
                }
            }
        }
    }
    let mut manifest_rows: BTreeMap<String, String> = BTreeMap::new();
    let mut receipts: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut states: BTreeMap<String, FileState> = BTreeMap::new();
    // Fresh receipt-grade hashes per stale file: the skip set below
    // compares these against the prior rows.
    let mut fresh_hashes: BTreeMap<String, Vec<SymbolHashes>> = BTreeMap::new();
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
    // Files stale by stat but identical by hash: receipt rows are a
    // pure function of the same bytes through the same extraction,
    // so every symbol is definitionally current. Proven by the file
    // hash, never recomputed — edge-touched files stay out (their
    // embedded related names may have moved with a neighbor).
    let mut hash_equal_pairs: BTreeSet<(String, String)> = BTreeSet::new();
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
                if !edge_touched.contains(path) {
                    if let Some(table) = fresh_tables.get(path) {
                        for symbol in &table.symbols {
                            hash_equal_pairs.insert((path.clone(), symbol.name.clone()));
                        }
                    }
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
                        fresh_hashes.insert(path.clone(), symbol_hashes(table, &text));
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
    // Receipt-driven fragment skip: symbols whose interface, doc,
    // and content hashes all match the prior rows keep their index
    // rows untouched. Edge-touched files are excluded (their embedded
    // related names may have moved), and a missing index writes
    // everything — a skip set against an empty store would serve
    // nothing.
    let prior_lines: Vec<String> = prior_receipts
        .values()
        .flat_map(|lines| lines.iter().cloned())
        .collect();
    let fresh_all: Vec<SymbolHashes> = fresh_hashes.values().flatten().cloned().collect();
    let index_path = state_dir.join(crate::index::INDEX_FILE);
    let index_missing = !index_path.exists();
    let mut skip = unchanged_symbols(&prior_lines, &fresh_all, &edge_touched, index_missing);
    // File-hash equality proves receipt equality without recompute;
    // the missing-index guard still applies (skipping against an
    // empty store would serve nothing).
    if !index_missing {
        skip.extend(hash_equal_pairs);
    }
    // Clean no-op fast path: no upserts and no purges means every row
    // is already live, so the index open, DDL check, and transaction
    // are pure overhead — skipped, with nothing to account.
    let build_report = if upserts.is_empty() && index_deletes.is_empty() && !index_missing {
        crate::index::IndexBuildReport::default()
    } else {
        crate::index::build_index_with(&index_path, root, &upserts, &index_deletes, &skip)?
    };
    write_if_changed(&manifest_path, manifest_text.as_bytes())?;
    write_if_changed(&state_dir.join(RECEIPTS_FILE), receipts_text.as_bytes())?;
    write_if_changed(&state_dir.join(STATES_FILE), states_text.as_bytes())?;
    clear_query_hits(state_dir)?;
    Ok(SyncReport {
        files_seen: selection.files.len(),
        unchanged: unchanged + decision.unchanged.len(),
        changed,
        deleted,
        warnings: selection.warnings,
        fragments_rewritten: build_report.fragments_deleted + build_report.fragments_inserted,
    })
}

/// State-dir home for a manifest path (test and CLI seam).
#[must_use]
pub fn manifest_in(state_dir: &Path) -> PathBuf {
    state_dir.join(MANIFEST_FILE)
}
