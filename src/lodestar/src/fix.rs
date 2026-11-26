//! Standalone maintenance command: deterministic format/lint waves
//! with content fingerprints, a witness pass to fixpoint, journaled
//! intents with revert records, rename adoption, and stuck flags.
//! Reads live bytes plus receipts; never requires a fresh index, and
//! never gates index freshness (a missing toolchain is a pointer,
//! not a stall).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

/// Journal rows: one JSON object per applied change or adoption.
pub const JOURNAL_FILE: &str = "fix-journal.jsonl";
/// Write-ahead intents: one JSON file per unapplied plan.
pub const INTENTS_DIR: &str = "fix-intents";
/// Files still needing a human: sorted JSON list, cleared on fix.
pub const STUCK_FILE: &str = "fix-stuck.json";

/// Fix inputs: claimed extensions plus the wave budget.
#[derive(Debug, Clone)]
pub struct FixConfig {
    /// File extensions to claim, without dots.
    pub extensions: Vec<String>,
    /// Wave budget: waves stop at fixpoint, no-progress, or this cap.
    pub max_waves: usize,
    /// Report-only: compute verdicts, write nothing (no journal either).
    pub dry_run: bool,
}

impl FixConfig {
    /// Shipped languages: the extraction registry's extensions.
    #[must_use]
    pub fn default_languages() -> Self {
        Self {
            extensions: vec!["rs".to_string(), "py".to_string()],
            max_waves: 3,
            dry_run: false,
        }
    }
}

/// Fix failure: state-dir and workspace IO only. A missing toolchain
/// or a dirty file is a report row, never an error.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FixError {
    /// State dir unreachable or selection failed structurally.
    #[error("fix state unreachable: {0}")]
    State(String),
    /// Workspace root missing.
    #[error("workspace root missing: {0}")]
    RootMissing(String),
}

/// One format-rung verdict for a file's live text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormatVerdict {
    /// Toolchain rewrote the text; the loop verifies and journals it.
    Fixed(String),
    /// Toolchain is happy: no edit.
    Clean,
    /// Toolchain absent: skip with a pointer, never stall.
    Unavailable(String),
    /// Toolchain rejected the file: escalate with the reason.
    Failed(String),
}

/// One mechanical-lint verdict: pure, always available.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LintVerdict {
    /// Mechanical rewrite (whitespace/newline only).
    Fixed(String),
    /// Nothing mechanical to do.
    Clean,
    /// Needs judgment: escalate with the reason.
    Escalate(String),
}

/// Workspace clippy outcome: diagnostics escalate, never auto-fix.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClippyOutcome {
    /// Set when the rung never ran (no manifest, no cargo, offline gap).
    pub skipped: Option<String>,
    /// Per-file findings: (workspace-relative path, diagnostic).
    pub diagnostics: Vec<(String, String)>,
}

impl ClippyOutcome {
    /// No findings.
    #[must_use]
    pub fn clean() -> Self {
        Self::default()
    }
}

/// Injected toolchain seams: production shells the real tools, tests
/// inject stubs. Every runner is total: absence is a verdict, not a throw.
pub type FormatRunner = Arc<dyn Fn(&Path, &str) -> FormatVerdict + Send + Sync>;
/// Pure mechanical checks over file text.
pub type LintRunner = Arc<dyn Fn(&str) -> LintVerdict + Send + Sync>;
/// Workspace-level clippy sweep over the selected relative paths.
pub type ClippyRunner = Arc<dyn Fn(&Path, &[String]) -> ClippyOutcome + Send + Sync>;

/// The three rungs, bundled.
#[derive(Clone)]
pub struct Runners {
    /// Format rung (rustfmt when present).
    pub format: FormatRunner,
    /// Mechanical lint rung (always available).
    pub lint: LintRunner,
    /// Clippy sweep rung (advisory escalations only).
    pub clippy: ClippyRunner,
}

impl Runners {
    /// Explicit seams: tests name every behavior.
    #[must_use]
    pub fn stub(format: FormatRunner, lint: LintRunner, clippy: ClippyRunner) -> Self {
        Self {
            format,
            lint,
            clippy,
        }
    }

    /// Every rung reports clean: the convergence probe.
    #[must_use]
    pub fn clean() -> Self {
        Self {
            format: Arc::new(|_, _| FormatVerdict::Clean),
            lint: Arc::new(|_| LintVerdict::Clean),
            clippy: Arc::new(|_, _| ClippyOutcome::clean()),
        }
    }

    /// Format unavailable, lint mechanical, clippy clean: the hermetic
    /// default for tests that never touch a toolchain.
    #[must_use]
    pub fn mechanical() -> Self {
        Self {
            format: Arc::new(|_, _| FormatVerdict::Unavailable("rustfmt unavailable".to_string())),
            lint: Arc::new(|text| match mechanical_lint(text) {
                Some(fixed) => LintVerdict::Fixed(fixed),
                None => LintVerdict::Clean,
            }),
            clippy: Arc::new(|_, _| ClippyOutcome::clean()),
        }
    }

    /// Live tools: rustfmt via a staged temp file, mechanical lint,
    /// workspace cargo clippy offline (advisory only, never dials).
    #[must_use]
    pub fn production() -> Self {
        Self {
            format: Arc::new(rustfmt_candidate),
            lint: Arc::new(|text| match mechanical_lint(text) {
                Some(fixed) => LintVerdict::Fixed(fixed),
                None => LintVerdict::Clean,
            }),
            clippy: Arc::new(cargo_clippy),
        }
    }
}

/// Pure mechanical lint: strip trailing whitespace per line, end the
/// file with exactly one newline. `None` means already mechanical-clean.
#[must_use]
pub fn mechanical_lint(text: &str) -> Option<String> {
    let mut lines: Vec<&str> = text.lines().collect();
    for line in &mut lines {
        *line = line.trim_end();
    }
    let mut fixed = lines.join("\n");
    if text.ends_with('\n') || text.is_empty() {
        fixed.push('\n');
    }
    if fixed == text {
        None
    } else {
        Some(fixed)
    }
}

/// One journal row: what changed, keyed by content hashes so a killed
/// run reconciles instead of re-applying.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct JournalRecord {
    /// Stable id: sanitized path plus the pre-image hash prefix.
    pub id: String,
    /// Workspace-relative path.
    pub file: String,
    /// Hash the apply read.
    pub pre_hash: String,
    /// Hash the apply wrote.
    pub post_hash: String,
    /// Wave kind: `format`, `lint`, or `rename-adopt`.
    pub kind: String,
    /// Human-readable detail (rung note or `old -> new`).
    pub detail: String,
}

/// Restart verdict for one intent against the live hash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reconcile {
    /// Live bytes equal the post hash: the apply landed.
    Applied,
    /// Live bytes equal the pre hash: nothing landed, requeue.
    Requeue,
    /// Live bytes match neither: a human edited in between.
    HumanEdit,
}

/// Reconcile one intent: post means applied, pre means requeue,
///
/// anything else means a human edit.
#[must_use]
pub fn reconcile(record: &JournalRecord, live_hash: &str) -> Reconcile {
    if live_hash == record.post_hash {
        Reconcile::Applied
    } else if live_hash == record.pre_hash {
        Reconcile::Requeue
    } else {
        Reconcile::HumanEdit
    }
}

/// What one run did: fixed files, escalations, adoptions, staleness,
/// and whether the witness pass saw zero edits.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct FixReport {
    /// Selected files this run.
    pub files_seen: usize,
    /// Fixed files, sorted.
    pub fixed: Vec<String>,
    /// Files needing no work.
    pub clean: usize,
    /// (file, reason) needing a human, sorted by file.
    pub escalated: Vec<(String, String)>,
    /// Unique-name moves adopted this run.
    pub renames: Vec<Rename>,
    /// Live-vs-manifest drift observed (never gates anything).
    pub stale: Vec<StaleEntry>,
    /// Non-fatal notices (vanished files, skipped rungs).
    pub warnings: Vec<String>,
    /// Waves executed including the witness pass.
    pub waves_run: usize,
    /// The final pass made zero edits.
    pub converged: bool,
    /// Any rung skipped for a missing toolchain.
    pub toolchain_missing: bool,
    /// Where to point when the toolchain was missing.
    pub pointer: Option<String>,
    /// Whether clippy ran or was skipped, with the reason.
    pub clippy_note: Option<String>,
}

/// A unique-name move: the same symbol under a new path.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Rename {
    /// Prior workspace-relative path.
    pub from: String,
    /// New workspace-relative path.
    pub to: String,
    /// Symbol name that moved.
    pub name: String,
}

/// One live-vs-manifest drift row: informational only.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct StaleEntry {
    /// Workspace-relative path.
    pub path: String,
    /// `changed` or `missing`.
    pub reason: String,
}

/// What resume found in the write-ahead dir.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResumeReport {
    /// Intents whose post image is already live.
    pub applied: usize,
    /// Intent files to reprocess this run.
    pub requeued: Vec<String>,
    /// (file, note) where a human edited mid-intent.
    pub human: Vec<(String, String)>,
}

/// Pair unique-name moves: a name appearing exactly once before and
/// once after, under different paths, is an adoption. Shared names
/// never adopt (ambiguity escalates, never guesses).
#[must_use]
pub fn detect_renames(
    before: &[(String, String, String)],
    after: &[(String, String, String)],
) -> Vec<Rename> {
    let mut before_count: BTreeMap<&str, usize> = BTreeMap::new();
    let mut after_count: BTreeMap<&str, usize> = BTreeMap::new();
    for row in before {
        *before_count.entry(row.1.as_str()).or_default() += 1;
    }
    for row in after {
        *after_count.entry(row.1.as_str()).or_default() += 1;
    }
    let mut renames = Vec::new();
    for row in before {
        if before_count.get(row.1.as_str()) != Some(&1)
            || after_count.get(row.1.as_str()) != Some(&1)
        {
            continue;
        }
        if let Some(next) = after.iter().find(|next| next.1 == row.1) {
            if next.0 != row.0 {
                renames.push(Rename {
                    from: row.0.clone(),
                    to: next.0.clone(),
                    name: row.1.clone(),
                });
            }
        }
    }
    renames.sort_by(|a, b| a.name.cmp(&b.name).then(a.from.cmp(&b.from)));
    renames
}

/// Read one file's live bytes plus its content hash.
fn live_file(root: &Path, relative: &str) -> Option<(String, String)> {
    let text = std::fs::read_to_string(root.join(relative)).ok()?;
    let hash = common_core::hash::blake3_hex(text.as_bytes());
    Some((text, hash))
}

/// Stable intent id: filename-safe path plus the pre-image prefix.
fn intent_id(relative: &str, pre_hash: &str) -> String {
    let safe: String = relative
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let prefix: String = pre_hash.chars().take(16).collect();
    format!("{safe}-{prefix}")
}

/// Persist one write-ahead intent (atomic; retries overwrite by id).
pub fn write_intent(state_dir: &Path, record: &JournalRecord) -> std::io::Result<()> {
    let dir = state_dir.join(INTENTS_DIR);
    common_core::io::ensure_dir(&dir).map_err(std::io::Error::other)?;
    let raw = serde_json::to_string_pretty(record).map_err(std::io::Error::other)?;
    common_core::io::write_atomic(&dir.join(format!("{}.json", record.id)), raw.as_bytes())
}

/// Read all pending intents, sorted by id for determinism.
#[must_use]
pub fn read_intents(state_dir: &Path) -> Vec<JournalRecord> {
    let mut out = Vec::new();
    common_core::walk::walk_files(&state_dir.join(INTENTS_DIR), &["json"], |path| {
        if let Ok(raw) = std::fs::read_to_string(path) {
            if let Ok(record) = serde_json::from_str::<JournalRecord>(&raw) {
                out.push(record);
            }
        }
    });
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// Drop one intent after its journal lands (or its apply reverts).
pub fn clear_intent(state_dir: &Path, id: &str) {
    let _ = std::fs::remove_file(state_dir.join(INTENTS_DIR).join(format!("{id}.json")));
}

/// Append one journal row (created on first write).
fn append_journal(state_dir: &Path, record: &JournalRecord) -> Result<(), FixError> {
    let raw = serde_json::to_string(record)
        .map_err(|error| FixError::State(format!("journal unserializable: {error}")))?;
    let path = state_dir.join(JOURNAL_FILE);
    let mut prior = std::fs::read_to_string(&path).unwrap_or_default();
    prior.push_str(&raw);
    prior.push('\n');
    common_core::io::write_atomic(&path, prior.as_bytes())
        .map_err(|error| FixError::State(format!("journal unwritable: {error}")))?;
    Ok(())
}

/// Read all journal rows; corrupt lines drop (their intents reconcile
/// from live bytes, never from half a row).
#[must_use]
pub fn read_journal(state_dir: &Path) -> Vec<JournalRecord> {
    let mut out = Vec::new();
    let Ok(text) = std::fs::read_to_string(state_dir.join(JOURNAL_FILE)) else {
        return out;
    };
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(record) = serde_json::from_str::<JournalRecord>(line) {
            out.push(record);
        }
    }
    out
}

/// Read stuck flags; absent or corrupt reads as empty.
#[must_use]
pub fn read_stuck(state_dir: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(state_dir.join(STUCK_FILE)) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<String>>(&text).unwrap_or_default()
}

/// Rewrite stuck flags: prior stuck minus fixed, plus newly escalated.
fn write_stuck(state_dir: &Path, stuck: &[String]) -> Result<(), FixError> {
    let raw = serde_json::to_string(stuck)
        .map_err(|error| FixError::State(format!("stuck unserializable: {error}")))?;
    common_core::io::write_atomic(&state_dir.join(STUCK_FILE), raw.as_bytes())
        .map_err(|error| FixError::State(format!("stuck unwritable: {error}")))?;
    Ok(())
}

/// Reconcile write-ahead intents against live bytes: applied intents
/// clear (journaling the row when the kill landed between write and
/// journal), pre-image intents requeue, human edits clear with a note.
#[must_use]
pub fn resume(root: &Path, state_dir: &Path) -> ResumeReport {
    let mut report = ResumeReport::default();
    let journaled: BTreeSet<String> = read_journal(state_dir)
        .into_iter()
        .map(|row| row.id)
        .collect();
    for intent in read_intents(state_dir) {
        let live = live_file(root, &intent.file)
            .map(|(_, hash)| hash)
            .unwrap_or_default();
        match reconcile(&intent, &live) {
            Reconcile::Applied => {
                if !journaled.contains(&intent.id) {
                    let _ = append_journal(state_dir, &intent);
                }
                clear_intent(state_dir, &intent.id);
                report.applied += 1;
            }
            Reconcile::Requeue => {
                report.requeued.push(intent.file.clone());
            }
            Reconcile::HumanEdit => {
                clear_intent(state_dir, &intent.id);
                report.human.push((
                    intent.file.clone(),
                    "human edit since intent; re-analyzing this run".to_string(),
                ));
            }
        }
    }
    report.requeued.sort_unstable();
    report
}

/// Prior receipt triples for rename adoption: (path, name, hash).
fn prior_receipts(state_dir: &Path) -> Vec<(String, String, String)> {
    let mut rows = Vec::new();
    let Ok(text) = std::fs::read_to_string(state_dir.join(crate::sync::RECEIPTS_FILE)) else {
        return rows;
    };
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(row) = serde_json::from_str::<serde_json::Value>(line) {
            if let (Some(path), Some(name), Some(hash)) = (
                row.get("path").and_then(serde_json::Value::as_str),
                row.get("name").and_then(serde_json::Value::as_str),
                row.get("interface_hash")
                    .and_then(serde_json::Value::as_str),
            ) {
                rows.push((path.to_string(), name.to_string(), hash.to_string()));
            }
        }
    }
    rows
}

/// Fresh receipt rows for touched files, via the language registry.
fn fresh_rows(paths: &BTreeSet<String>, root: &Path) -> Vec<(String, String, String)> {
    let plugins = crate::extract::plugins();
    let mut rows = Vec::new();
    for path in paths {
        let Some((text, _)) = live_file(root, path) else {
            continue;
        };
        let Ok(Some(table)) = crate::extract::extract_file(&plugins, path, &text) else {
            continue;
        };
        for symbol in &table.symbols {
            rows.push((
                path.clone(),
                symbol.name.clone(),
                crate::sync::interface_hash(
                    symbol.kind,
                    &symbol.name,
                    symbol.start_line,
                    symbol.end_line,
                ),
            ));
        }
    }
    rows
}

/// Fix `root` into `state_dir`: resume intents, wave format then lint
/// to fixpoint, sweep clippy once for advisory escalations, adopt
/// renames, persist stuck flags. Reads live bytes plus receipts;
/// never requires a fresh index and never edits the index.
pub fn run_fix(
    root: &Path,
    state_dir: &Path,
    config: &FixConfig,
    runners: &Runners,
) -> Result<FixReport, FixError> {
    if !root.is_dir() {
        return Err(FixError::RootMissing(root.display().to_string()));
    }
    if !config.dry_run {
        common_core::io::ensure_dir(state_dir)
            .map_err(|error| FixError::State(format!("state dir unreachable: {error}")))?;
    }
    let mut report = FixReport::default();
    if !config.dry_run {
        let resumed = resume(root, state_dir);
        report.applied_resumed(resumed);
    }
    let selection = match crate::sync::select(root, &config.extensions) {
        Ok(selection) => selection,
        Err(crate::sync::SyncError::EmptySelection { claimed, detail }) => {
            report
                .warnings
                .push(format!("selection empty ({claimed} claimed): {detail}"));
            return Ok(report);
        }
        Err(error) => return Err(FixError::State(error.to_string())),
    };
    report.files_seen = selection.files.len();
    let mut fixed: BTreeSet<String> = BTreeSet::new();
    let mut escalated: BTreeMap<String, String> = BTreeMap::new();
    let mut examined_clean: BTreeSet<String> = BTreeSet::new();
    let waves = config.max_waves.max(1);
    for _ in 0..waves {
        let mut wave_fixed = 0usize;
        for file in &selection.files {
            let relative = file.relative.clone();
            if escalated.contains_key(&relative) {
                continue;
            }
            let Some((text, pre_hash)) = live_file(root, &relative) else {
                report
                    .warnings
                    .push(format!("{relative} vanished mid-run; skipped"));
                continue;
            };
            let mut current = text.clone();
            match (runners.format)(&root.join(&relative), &current) {
                FormatVerdict::Fixed(next) if next != current => current = next,
                FormatVerdict::Fixed(_) | FormatVerdict::Clean => {}
                FormatVerdict::Unavailable(note) => {
                    report.toolchain_missing = true;
                    report.pointer = Some(format!(
                        "{note}; re-run `lodestar fix` once the toolchain returns"
                    ));
                }
                FormatVerdict::Failed(reason) => {
                    escalated.insert(relative, reason);
                    continue;
                }
            }
            let kind = if current == text { "lint" } else { "format" };
            match (runners.lint)(&current) {
                LintVerdict::Fixed(next) if next != current => current = next,
                LintVerdict::Fixed(_) | LintVerdict::Clean => {}
                LintVerdict::Escalate(reason) => {
                    escalated.insert(relative.clone(), reason);
                }
            }
            if current == text {
                examined_clean.insert(relative);
                continue;
            }
            let post_hash = common_core::hash::blake3_hex(current.as_bytes());
            let record = JournalRecord {
                id: intent_id(&relative, &pre_hash),
                file: relative.clone(),
                pre_hash,
                post_hash,
                kind: kind.to_string(),
                detail: format!("{kind} wave"),
            };
            if config.dry_run {
                fixed.insert(relative);
                wave_fixed += 1;
                continue;
            }
            write_intent(state_dir, &record)
                .map_err(|error| FixError::State(format!("intent unwritable: {error}")))?;
            common_core::io::write_atomic(&root.join(&relative), current.as_bytes())
                .map_err(|error| FixError::State(format!("{relative} unwritable: {error}")))?;
            append_journal(state_dir, &record)?;
            clear_intent(state_dir, &record.id);
            fixed.insert(relative);
            wave_fixed += 1;
        }
        report.waves_run += 1;
        if wave_fixed == 0 {
            report.converged = true;
            break;
        }
    }
    let rels: Vec<String> = selection.files.iter().map(|f| f.relative.clone()).collect();
    let clippy = (runners.clippy)(root, &rels);
    report.clippy_note.clone_from(&clippy.skipped);
    for (file, diagnostic) in clippy.diagnostics {
        escalated.entry(file).or_insert(diagnostic);
    }
    if !config.dry_run && !fixed.is_empty() {
        let mut after: Vec<(String, String, String)> = prior_receipts(state_dir)
            .into_iter()
            .filter(|row| !fixed.contains(&row.0))
            .collect();
        after.extend(fresh_rows(&fixed, root));
        let before: Vec<(String, String, String)> = {
            let mut prior = prior_receipts(state_dir);
            prior.sort();
            prior.dedup();
            prior
        };
        for rename in detect_renames(&before, &after) {
            let record = JournalRecord {
                id: format!("rename-{}", intent_id(&rename.to, &rename.name)),
                file: rename.to.clone(),
                pre_hash: String::new(),
                post_hash: String::new(),
                kind: "rename-adopt".to_string(),
                detail: format!("{} -> {}", rename.from, rename.to),
            };
            append_journal(state_dir, &record)?;
            report.renames.push(rename);
        }
    }
    report.fixed = fixed.into_iter().collect();
    report.clean = report
        .files_seen
        .saturating_sub(report.fixed.len() + escalated.len());
    report.escalated = escalated.into_iter().collect();
    report.stale = verify_sweep(root, state_dir);
    if !config.dry_run {
        let prior_stuck: BTreeSet<String> = read_stuck(state_dir).into_iter().collect();
        let fixed_set: BTreeSet<String> = report.fixed.iter().cloned().collect();
        // A file examined end-to-end with no fix and no escalation
        // proves its stuck cause cleared: drop it alongside fixes.
        let mut stuck: BTreeSet<String> = prior_stuck
            .into_iter()
            .filter(|file| !fixed_set.contains(file) && !examined_clean.contains(file))
            .collect();
        stuck.extend(report.escalated.iter().map(|(file, _)| file.clone()));
        let stuck: Vec<String> = stuck.into_iter().collect();
        write_stuck(state_dir, &stuck)?;
    }
    Ok(report)
}

impl FixReport {
    /// Fold a resume pass into the report: human edits surface as
    /// warnings, requeued files simply run this run.
    fn applied_resumed(&mut self, resumed: ResumeReport) {
        for (file, note) in resumed.human {
            self.warnings.push(format!("{file}: {note}"));
        }
    }
}

/// Live-vs-manifest drift: changed or missing bytes per cached row.
/// Informational only — the fix loop reports staleness, never gates it.
#[must_use]
pub fn verify_sweep(root: &Path, state_dir: &Path) -> Vec<StaleEntry> {
    let mut stale = Vec::new();
    let Ok(text) = std::fs::read_to_string(state_dir.join(crate::sync::STATES_FILE)) else {
        return stale;
    };
    let states: BTreeMap<String, crate::sync::FileState> =
        serde_json::from_str(&text).unwrap_or_default();
    for (path, cached) in &states {
        match std::fs::read(root.join(path)) {
            Ok(bytes) => {
                if common_core::hash::blake3_hex(&bytes) != cached.hash {
                    stale.push(StaleEntry {
                        path: path.clone(),
                        reason: "changed".to_string(),
                    });
                }
            }
            Err(_) => stale.push(StaleEntry {
                path: path.clone(),
                reason: "missing".to_string(),
            }),
        }
    }
    stale.sort_by(|a, b| a.path.cmp(&b.path));
    stale
}

/// Stage text through the real `rustfmt` via a temp file: absence is
/// `Unavailable`, rejection is `Failed`, identity is `Clean`.
fn rustfmt_candidate(path: &Path, text: &str) -> FormatVerdict {
    if path.extension().and_then(|ext| ext.to_str()) != Some("rs") {
        return FormatVerdict::Clean;
    }
    if std::process::Command::new("rustfmt")
        .arg("--version")
        .output()
        .is_err()
    {
        return FormatVerdict::Unavailable("rustfmt unavailable".to_string());
    }
    let child = std::process::Command::new("rustfmt")
        .args(["--edition", "2021", "--emit", "stdout"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|_| FormatVerdict::Unavailable("rustfmt unavailable".to_string()));
    let mut child = match child {
        Ok(child) => child,
        Err(verdict) => return verdict,
    };
    use std::io::Write as _;
    let wrote = child
        .stdin
        .as_mut()
        .is_some_and(|stdin| stdin.write_all(text.as_bytes()).is_ok());
    if !wrote {
        let _ = child.kill();
        return FormatVerdict::Failed("cannot feed rustfmt".to_string());
    }
    let output = child.wait_with_output();
    let Ok(output) = output else {
        return FormatVerdict::Unavailable("rustfmt unavailable".to_string());
    };
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        let first = detail.lines().next().unwrap_or("rustfmt rejected the file");
        return FormatVerdict::Failed(format!("rustfmt: {first}"));
    }
    let formatted = String::from_utf8_lossy(&output.stdout).into_owned();
    if formatted == text {
        FormatVerdict::Clean
    } else {
        FormatVerdict::Fixed(formatted)
    }
}

/// One workspace `cargo clippy` offline: findings escalate per file,
/// never auto-fix. No manifest, no cargo, or an offline gap skips the
/// rung with the reason recorded.
fn cargo_clippy(root: &Path, files: &[String]) -> ClippyOutcome {
    if !root.join("Cargo.toml").is_file() {
        return ClippyOutcome {
            skipped: Some("no Cargo.toml under root; clippy rung skipped".to_string()),
            diagnostics: Vec::new(),
        };
    }
    if std::process::Command::new("cargo")
        .arg("--version")
        .output()
        .is_err()
    {
        return ClippyOutcome {
            skipped: Some("cargo unavailable; clippy rung skipped".to_string()),
            diagnostics: Vec::new(),
        };
    }
    let output = std::process::Command::new("cargo")
        .args(["clippy", "--offline", "--message-format", "short"])
        .current_dir(root)
        .output();
    let Ok(output) = output else {
        return ClippyOutcome {
            skipped: Some("cargo clippy could not start; rung skipped".to_string()),
            diagnostics: Vec::new(),
        };
    };
    let known: BTreeSet<&str> = files.iter().map(String::as_str).collect();
    let mut diagnostics = Vec::new();
    let combined = String::from_utf8_lossy(&output.stdout).into_owned()
        + &String::from_utf8_lossy(&output.stderr);
    for line in combined.lines() {
        let mut parts = line.splitn(5, ':');
        let (Some(path), Some(line_no), Some(_col), Some(kind), Some(_msg)) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            continue;
        };
        if !line_no.trim().chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let kind = kind.trim();
        if kind != "warning" && kind != "error" {
            continue;
        }
        let rel = path.trim().trim_start_matches("./");
        if known.contains(rel) {
            diagnostics.push((rel.to_string(), line.trim().to_string()));
        }
    }
    diagnostics.sort();
    diagnostics.dedup();
    ClippyOutcome {
        skipped: None,
        diagnostics,
    }
}
