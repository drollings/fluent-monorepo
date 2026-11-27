//! Mechanical comment repairs over calibrated verdicts: template
//! placeholders and proven renames auto-apply with receipts; human
//! prose yields drafts and stays byte-identical. Reads live bytes
//! plus the earned scores; never runs inside sync or query.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Journal rows for applied comment repairs, one JSON object each.
pub const COMMENT_JOURNAL_FILE: &str = "comment-journal.jsonl";
/// Review packets for human prose, one sorted JSON document.
pub const COMMENT_DRAFTS_FILE: &str = "comment-drafts.json";

/// Comment-fix failure: state-dir and workspace IO only. A missing
/// scores store degrades to rule-only (warned, never fatal); a
/// conflicting verdict degrades to a draft (never an edit).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CommentFixError {
    /// State dir unreachable or selection failed structurally.
    #[error("comment fix state unreachable: {0}")]
    State(String),
    /// Workspace root missing.
    #[error("workspace root missing: {0}")]
    RootMissing(String),
}

/// Comment-fix inputs: claimed extensions, dry-run, an optional
/// model filter for the stored tier, and the proven old→new
/// rename mappings (rename adoption output or operator-supplied;
/// liveness and uniqueness are verified before anything applies).
#[derive(Debug, Clone, Default)]
pub struct CommentFixConfig {
    /// File extensions to claim, without dots.
    pub extensions: Vec<String>,
    /// Report-only: compute verdicts, write nothing.
    pub dry_run: bool,
    /// Honor stored rows only from this model (`None` honors any).
    pub model: Option<String>,
    /// Proven rename mappings consumed by the rename class.
    pub renames: BTreeMap<String, String>,
}

impl CommentFixConfig {
    /// Shipped languages: the extraction registry's extensions.
    #[must_use]
    pub fn default_languages() -> Self {
        Self {
            extensions: vec!["rs".to_string(), "py".to_string()],
            dry_run: false,
            model: None,
            renames: BTreeMap::new(),
        }
    }
}

/// The mechanical allowlist: exactly these classes auto-apply.
/// Everything else escalates as a draft packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MechanicalClass {
    /// Whole-doc machine placeholder regenerated as a stub.
    TemplatePlaceholder,
    /// Dead token replaced via a proven rename mapping.
    RenamePropagation,
}

impl MechanicalClass {
    /// Stable journal spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            MechanicalClass::TemplatePlaceholder => "template",
            MechanicalClass::RenamePropagation => "rename",
        }
    }
}

/// One applied repair: symbol-granular receipt with the exact
/// pre/post source lines, so a revert restores bytes, not intent.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CommentReceipt {
    /// Stable id: sanitized path plus symbol plus class plus hash.
    pub id: String,
    /// Workspace-relative path.
    pub file: String,
    /// Owning symbol name.
    pub symbol: String,
    /// `template`, `rename`, or `comment-revert`.
    pub class: String,
    /// Doc text before the repair.
    pub pre_doc: String,
    /// Doc text after the repair.
    pub post_doc: String,
    /// Exact source lines replaced (revert-grade bytes).
    pub pre_lines: Vec<String>,
    /// Exact source lines written.
    pub post_lines: Vec<String>,
    /// Content hash of the file before the repair.
    pub pre_hash: String,
    /// Content hash of the file after the repair.
    pub post_hash: String,
    /// Corroborating model verdict, if a hash-verified row existed.
    pub model_verdict: Option<String>,
    /// Live rule that corroborated (`template` or `dead-ref`).
    pub rule: String,
    /// Human-readable detail (mapping or stub note).
    pub note: String,
}

/// One escalation packet: human prose needing review, never edited.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DraftPacket {
    /// Workspace-relative path.
    pub file: String,
    /// Owning symbol name.
    pub symbol: String,
    /// `stale`, `verbose`, or `unjudged`.
    pub verdict: String,
    /// Strongest signal (`dead-ref`, `todo`, `template`,
    /// `model-stale`, or `model-verbose`).
    pub rule: String,
    /// Why this escalated instead of auto-applying.
    pub reason: String,
    /// First 120 chars of the doc (never the whole file).
    pub excerpt: String,
}

/// What one comment-fix run did: fixed files, drafts for humans,
/// and whether a rerun would change nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct CommentFixReport {
    /// Selected files examined.
    pub files_seen: usize,
    /// Fixed files, sorted.
    pub fixed: Vec<String>,
    /// Escalation packets, sorted by file then symbol.
    pub drafts: Vec<DraftPacket>,
    /// Examined files needing nothing.
    pub clean: usize,
    /// Test paths and unparseable files skipped without judgment.
    pub skipped: usize,
    /// Non-fatal notices.
    pub warnings: Vec<String>,
    /// The run applied zero edits.
    pub converged: bool,
}

/// What one revert run did: restored files, skips, and warnings.
/// Human edits since the repair are reported, never clobbered.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct CommentRevertReport {
    /// Restored files, sorted.
    pub reverted: Vec<String>,
    /// Receipts skipped (already reverted or human-edited).
    pub skipped: Vec<String>,
    /// Non-fatal notices (human edits, missing files).
    pub warnings: Vec<String>,
}

/// Test-only paths stay out of the loop: automation never edits
/// tests, so comment repairs skip test trees by construction.
#[must_use]
pub fn is_test_path(relative: &str) -> bool {
    let normalized = relative.replace('\\', "/");
    if normalized
        .split('/')
        .any(|part| part == "tests" || part == "test")
    {
        return true;
    }
    let file = normalized.rsplit('/').next().unwrap_or_default();
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    stem == "test" || stem.starts_with("test_") || stem.ends_with("_test")
}

/// Whether a whole doc is a machine-owned placeholder: the closed
/// template heads with at most a short filler tail (no sentence
/// terminator, so placeholder-plus-human-prose stays human).
#[must_use]
pub fn is_machine_placeholder(doc: &str) -> bool {
    let mut normalized = doc.trim().to_lowercase();
    if normalized.ends_with('.') {
        normalized.pop();
    }
    let normalized = normalized.trim_end().to_string();
    if normalized == "xxx" || normalized == "tbd" {
        return true;
    }
    for head in ["todo: add documentation", "lorem ipsum"] {
        if let Some(rest) = normalized.strip_prefix(head) {
            let rest = rest.trim();
            if rest.len() <= 32 && !rest.contains(['.', '!', '?', '\n']) {
                return true;
            }
        }
    }
    false
}

/// Deterministic stub for a placeholder doc: symbol-grounded, so
/// the repaired doc names something alive and fires no detector.
#[must_use]
pub fn template_stub(symbol: &str) -> String {
    format!("Documents `{symbol}`.")
}

/// Whole-word replacement of one dead token by its proven rename.
/// `None` means no occurrence (or a vacuous mapping): the caller
/// treats absence as a draft, never as an edit.
#[must_use]
pub fn rename_doc_text(doc: &str, old: &str, new: &str) -> Option<String> {
    if old.is_empty() || new.is_empty() || old == new {
        return None;
    }
    let mut out = String::with_capacity(doc.len());
    let mut changed = false;
    let mut rest = doc;
    while let Some(at) = rest.find(old) {
        let before = &rest[..at];
        let after = &rest[at + old.len()..];
        let boundary_before = before
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
        let boundary_after = after
            .chars()
            .next()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
        out.push_str(before);
        if boundary_before && boundary_after {
            out.push_str(new);
            changed = true;
        } else {
            out.push_str(old);
        }
        rest = after;
    }
    out.push_str(rest);
    if changed {
        Some(out)
    } else {
        None
    }
}

/// Read all journal rows; corrupt lines drop (receipts verify
/// against live bytes, never against half a row).
#[must_use]
pub fn read_receipts(state_dir: &Path) -> Vec<CommentReceipt> {
    let mut out = Vec::new();
    let Ok(text) = std::fs::read_to_string(state_dir.join(COMMENT_JOURNAL_FILE)) else {
        return out;
    };
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(record) = serde_json::from_str::<CommentReceipt>(line) {
            out.push(record);
        }
    }
    out
}

/// Read stored drafts; absent or corrupt reads as empty.
#[must_use]
pub fn read_drafts(state_dir: &Path) -> Vec<DraftPacket> {
    let Ok(text) = std::fs::read_to_string(state_dir.join(COMMENT_DRAFTS_FILE)) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<DraftPacket>>(&text).unwrap_or_default()
}

/// Append one receipt row (created on first write).
fn append_receipt(state_dir: &Path, record: &CommentReceipt) -> Result<(), CommentFixError> {
    let raw = serde_json::to_string(record)
        .map_err(|error| CommentFixError::State(format!("receipt unserializable: {error}")))?;
    let path = state_dir.join(COMMENT_JOURNAL_FILE);
    let mut prior = std::fs::read_to_string(&path).unwrap_or_default();
    prior.push_str(&raw);
    prior.push('\n');
    common_core::io::write_atomic(&path, prior.as_bytes())
        .map_err(|error| CommentFixError::State(format!("journal unwritable: {error}")))?;
    Ok(())
}

/// Persist drafts sorted by file then symbol (one document).
fn write_drafts(state_dir: &Path, drafts: &[DraftPacket]) -> Result<(), CommentFixError> {
    let raw = serde_json::to_string_pretty(drafts)
        .map_err(|error| CommentFixError::State(format!("drafts unserializable: {error}")))?;
    common_core::io::write_atomic(&state_dir.join(COMMENT_DRAFTS_FILE), raw.as_bytes())
        .map_err(|error| CommentFixError::State(format!("drafts unwritable: {error}")))?;
    Ok(())
}

/// Stable receipt id: filename-safe path plus symbol, class, and
/// the pre-image doc prefix (reruns converge instead of duplicating).
fn receipt_id(relative: &str, symbol: &str, class: &str, pre_doc: &str) -> String {
    let safe: String = relative
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let prefix: String = crate::detectors::doc_hash(pre_doc)
        .chars()
        .take(12)
        .collect();
    format!("comment-{safe}-{symbol}-{class}-{prefix}")
}

/// Stored model verdict for one doc: the row must match the live
/// content hash (plus file and symbol), and an optional model
/// filter. Anything else reads as absent — stale rows never steer.
fn model_verdict_for(
    conn: &rusqlite::Connection,
    model_filter: Option<&str>,
    file: &str,
    symbol: &str,
    doc: &str,
) -> Option<super::scoring::ClosedVerdict> {
    let row = crate::scores::get_score(
        conn,
        &crate::detectors::doc_hash(doc),
        file,
        symbol,
        crate::scores::ScoreSource::Model,
    )
    .ok()??;
    if let Some(want) = model_filter {
        if row.model != want {
            return None;
        }
    }
    Some(row.verdict)
}

/// One verified edit waiting for its file write: the doc, its
/// replacement, and the corroboration that earned the auto-apply.
struct PlannedFix {
    doc: crate::detectors::DocComment,
    new_doc: String,
    class: MechanicalClass,
    rule: &'static str,
    model: Option<super::scoring::ClosedVerdict>,
    note: String,
}

/// One planned outcome per doc: an allowlisted auto-fix with its
/// corroboration, a draft packet for humans, or a skip.
enum Plan {
    AutoFix {
        new_doc: String,
        class: MechanicalClass,
        rule: &'static str,
        model: Option<super::scoring::ClosedVerdict>,
        note: String,
    },
    Draft {
        verdict: &'static str,
        rule: &'static str,
        reason: String,
    },
    Skip,
}

/// Plan one doc: live rules first, hash-verified model rows second,
/// conflicts and quote-block styles degrading to drafts by design.
fn plan_doc(
    doc: &crate::detectors::DocComment,
    known: &BTreeSet<String>,
    renames: &BTreeMap<String, String>,
    model: Option<super::scoring::ClosedVerdict>,
) -> Plan {
    let markers = crate::detectors::template_markers(&doc.text);
    let dead = crate::detectors::dead_refs(&doc.text, known);
    let todos = crate::detectors::todo_markers(&doc.text);
    let model_word = |verdict: super::scoring::ClosedVerdict| match verdict {
        super::scoring::ClosedVerdict::Stale => "stale",
        super::scoring::ClosedVerdict::Ok => "ok",
        super::scoring::ClosedVerdict::Verbose => "verbose",
    };
    if is_machine_placeholder(&doc.text) && !markers.is_empty() {
        if model == Some(super::scoring::ClosedVerdict::Ok) {
            return Plan::Draft {
                verdict: "stale",
                rule: "template",
                reason: "model verdict Ok contradicts the placeholder marker; human review"
                    .to_string(),
            };
        }
        if doc.from_docstring {
            return Plan::Draft {
                verdict: "stale",
                rule: "template",
                reason: "quote-block surgery deferred; human review".to_string(),
            };
        }
        return Plan::AutoFix {
            new_doc: template_stub(&doc.symbol),
            class: MechanicalClass::TemplatePlaceholder,
            rule: "template",
            model,
            note: format!(
                "placeholder regenerated as a stub{}",
                model.map_or(String::new(), |verdict| format!(
                    " (model corroborates: {})",
                    model_word(verdict)
                ))
            ),
        };
    }
    let proven = dead.iter().find_map(|token| {
        renames.get(token).filter(|next| {
            *next != token && known.contains(*next) && !known.contains(token.as_str())
        })
    });
    if let Some(target) = proven {
        let old = dead
            .iter()
            .find(|token| renames.get(*token) == Some(target))
            .expect("proven token");
        if model == Some(super::scoring::ClosedVerdict::Ok) {
            return Plan::Draft {
                verdict: "stale",
                rule: "dead-ref",
                reason: format!(
                    "model verdict Ok contradicts the dead reference `{old}`; human review"
                ),
            };
        }
        if doc.from_docstring {
            return Plan::Draft {
                verdict: "stale",
                rule: "dead-ref",
                reason: "quote-block surgery deferred; human review".to_string(),
            };
        }
        if let Some(new_doc) = rename_doc_text(&doc.text, old, target) {
            return Plan::AutoFix {
                new_doc,
                class: MechanicalClass::RenamePropagation,
                rule: "dead-ref",
                model,
                note: format!("`{old}` adopted as `{target}`"),
            };
        }
    }
    if !dead.is_empty() {
        let mut names = dead.clone();
        names.sort_unstable();
        return Plan::Draft {
            verdict: "stale",
            rule: "dead-ref",
            reason: format!(
                "references {} with no proven rename; human review",
                names.join(", ")
            ),
        };
    }
    if !todos.is_empty() {
        if model == Some(super::scoring::ClosedVerdict::Stale) {
            return Plan::Draft {
                verdict: "stale",
                rule: "todo",
                reason: "aging judgment needs a human; human review".to_string(),
            };
        }
        return Plan::Skip;
    }
    match model {
        Some(super::scoring::ClosedVerdict::Stale) => Plan::Draft {
            verdict: "stale",
            rule: "model-stale",
            reason: "no live rule corroborates the model verdict; human review".to_string(),
        },
        Some(super::scoring::ClosedVerdict::Verbose) => Plan::Draft {
            verdict: "verbose",
            rule: "model-verbose",
            reason: "rewording needs a human; human review".to_string(),
        },
        _ => Plan::Skip,
    }
}

/// Strip one line-comment marker (`///` or `#`) with its indent,
/// returning the indent, marker, separator, and body for rebuilds.
fn split_marker(line: &str) -> Option<(String, &'static str, String, String)> {
    let trimmed = line.trim_start();
    let indent = line[..line.len() - trimmed.len()].to_string();
    for marker in ["///", "#"] {
        if let Some(rest) = trimmed.strip_prefix(marker) {
            let separator = if rest.starts_with(' ') {
                " ".to_string()
            } else {
                String::new()
            };
            let body = rest.strip_prefix(' ').unwrap_or(rest).to_string();
            return Some((indent, marker, separator, body));
        }
    }
    None
}

/// Rebuild replacement lines in the original marker style.
fn rebuild_lines(old_lines: &[String], new_doc: &str) -> Option<Vec<String>> {
    let (indent, marker, separator, _) = split_marker(&old_lines[0])?;
    let mut rebuilt = Vec::new();
    for body in new_doc.split('\n') {
        if body.is_empty() {
            rebuilt.push(format!("{indent}{marker}").trim_end().to_string());
        } else {
            rebuilt.push(format!("{indent}{marker}{separator}{body}"));
        }
    }
    Some(rebuilt)
}

/// Verify a stored line run still matches the live doc, then swap
/// in rebuilt lines. Line-count changes are confined to template
/// regeneration (proven mapping swaps stay 1:1 by construction).
fn swap_doc_lines(
    lines: &mut Vec<String>,
    start: usize,
    pre_lines: &[String],
    post_lines: &[String],
) -> bool {
    let end = start + pre_lines.len();
    if end > lines.len() || lines[start..end] != *pre_lines {
        return false;
    }
    lines.splice(start..end, post_lines.iter().cloned());
    true
}

/// Find a contiguous line run exactly once; ambiguity (zero or
/// several matches) refuses the swap instead of guessing.
fn find_run(lines: &[String], run: &[String]) -> Option<usize> {
    if run.is_empty() || run.len() > lines.len() {
        return None;
    }
    let mut found = None;
    for start in 0..=lines.len() - run.len() {
        if lines[start..start + run.len()] == *run {
            if found.is_some() {
                return None;
            }
            found = Some(start);
        }
    }
    found
}

/// Fix comment docs under `root`: verify-before-act on every tier,
/// auto-apply the allowlist with receipts, draft everything else.
/// Reads live bytes plus the earned scores; never touches the index.
pub fn run_comment_fix(
    root: &Path,
    state_dir: &Path,
    config: &CommentFixConfig,
) -> Result<CommentFixReport, CommentFixError> {
    if !root.is_dir() {
        return Err(CommentFixError::RootMissing(root.display().to_string()));
    }
    if !config.dry_run {
        common_core::io::ensure_dir(state_dir)
            .map_err(|error| CommentFixError::State(format!("state dir unreachable: {error}")))?;
    }
    let mut report = CommentFixReport::default();
    let selection = match crate::sync::select(root, &config.extensions) {
        Ok(selection) => selection,
        Err(crate::sync::SyncError::EmptySelection { claimed, detail }) => {
            report
                .warnings
                .push(format!("selection empty ({claimed} claimed): {detail}"));
            report.converged = true;
            return Ok(report);
        }
        Err(error) => return Err(CommentFixError::State(error.to_string())),
    };
    let plugins = crate::extract::plugins();
    struct Facts {
        relative: String,
        text: String,
        docs: Vec<crate::detectors::DocComment>,
    }
    let mut files = Vec::new();
    let mut known = BTreeSet::new();
    for file in &selection.files {
        if is_test_path(&file.relative) {
            report.skipped += 1;
            continue;
        }
        let Ok(text) = std::fs::read_to_string(root.join(&file.relative)) else {
            report.skipped += 1;
            report
                .warnings
                .push(format!("{} unreadable; skipped", file.relative));
            continue;
        };
        let table = match crate::extract::extract_file(&plugins, &file.relative, &text) {
            Ok(Some(table)) => table,
            Ok(None) => {
                report.skipped += 1;
                continue;
            }
            Err(error) => {
                report.skipped += 1;
                report
                    .warnings
                    .push(format!("{} unparsed; skipped: {error}", file.relative));
                continue;
            }
        };
        for symbol in &table.symbols {
            known.insert(symbol.name.clone());
        }
        let docs = crate::detectors::extract_doc_comments(&file.relative, &text, &table.symbols);
        files.push(Facts {
            relative: file.relative.clone(),
            text,
            docs,
        });
    }
    report.files_seen = files.len();
    let scores_path = state_dir.join(crate::scores::SCORES_FILE);
    let scores = if scores_path.is_file() {
        match crate::scores::open_scores(state_dir) {
            Ok(conn) => Some(conn),
            Err(error) => {
                report
                    .warnings
                    .push(format!("scores unreadable; rule-only run: {error}"));
                None
            }
        }
    } else {
        None
    };
    let mut fixed: BTreeSet<String> = BTreeSet::new();
    let mut drafted_files: BTreeSet<String> = BTreeSet::new();
    let mut drafts: Vec<DraftPacket> = Vec::new();
    for facts in &files {
        let mut lines: Vec<String> = facts.text.split('\n').map(str::to_string).collect();
        let mut dirty = false;
        let mut planned: Vec<PlannedFix> = Vec::new();
        for doc in &facts.docs {
            let model = scores.as_ref().and_then(|conn| {
                model_verdict_for(
                    conn,
                    config.model.as_deref(),
                    &facts.relative,
                    &doc.symbol,
                    &doc.text,
                )
            });
            match plan_doc(doc, &known, &config.renames, model) {
                Plan::Skip => {}
                Plan::Draft {
                    verdict,
                    rule,
                    reason,
                } => {
                    drafts.push(DraftPacket {
                        file: facts.relative.clone(),
                        symbol: doc.symbol.clone(),
                        verdict: verdict.to_string(),
                        rule: rule.to_string(),
                        reason,
                        excerpt: doc.text.chars().take(120).collect(),
                    });
                    drafted_files.insert(facts.relative.clone());
                }
                Plan::AutoFix {
                    new_doc,
                    class,
                    rule,
                    model,
                    note,
                } => {
                    planned.push(PlannedFix {
                        doc: doc.clone(),
                        new_doc,
                        class,
                        rule,
                        model,
                        note,
                    });
                }
            }
        }
        planned.sort_by_key(|plan| std::cmp::Reverse(plan.doc.doc_start));
        let mut file_receipts = Vec::new();
        for plan in &planned {
            let doc = &plan.doc;
            let start = (doc.doc_start as usize).saturating_sub(1);
            let end = doc.doc_end as usize;
            if end > lines.len() || start >= end {
                report.warnings.push(format!(
                    "{}:{} range out of bounds; skipped",
                    facts.relative, doc.symbol
                ));
                continue;
            }
            let pre_lines: Vec<String> = lines[start..end].to_vec();
            let stripped: Vec<String> = pre_lines
                .iter()
                .filter_map(|line| split_marker(line).map(|(_, _, _, body)| body))
                .collect();
            if stripped.join("\n") != doc.text {
                report.warnings.push(format!(
                    "{}:{} doc moved mid-run; skipped",
                    facts.relative, doc.symbol
                ));
                continue;
            }
            let Some(post_lines) = rebuild_lines(&pre_lines, &plan.new_doc) else {
                report.warnings.push(format!(
                    "{}:{} unknown comment style; skipped",
                    facts.relative, doc.symbol
                ));
                continue;
            };
            let mut probe = lines.clone();
            if !swap_doc_lines(&mut probe, start, &pre_lines, &post_lines) {
                report.warnings.push(format!(
                    "{}:{} swap refused; skipped",
                    facts.relative, doc.symbol
                ));
                continue;
            }
            lines = probe;
            dirty = true;
            let model_word = plan.model.map(|verdict| match verdict {
                super::scoring::ClosedVerdict::Stale => "stale".to_string(),
                super::scoring::ClosedVerdict::Ok => "ok".to_string(),
                super::scoring::ClosedVerdict::Verbose => "verbose".to_string(),
            });
            file_receipts.push(CommentReceipt {
                id: receipt_id(&facts.relative, &doc.symbol, plan.class.as_str(), &doc.text),
                file: facts.relative.clone(),
                symbol: doc.symbol.clone(),
                class: plan.class.as_str().to_string(),
                pre_doc: doc.text.clone(),
                post_doc: plan.new_doc.clone(),
                pre_lines: pre_lines.clone(),
                post_lines: post_lines.clone(),
                pre_hash: String::new(),
                post_hash: String::new(),
                model_verdict: model_word,
                rule: plan.rule.to_string(),
                note: plan.note.clone(),
            });
        }
        if dirty {
            fixed.insert(facts.relative.clone());
            let next = lines.join("\n");
            if !config.dry_run {
                common_core::io::write_atomic(&root.join(&facts.relative), next.as_bytes())
                    .map_err(|error| {
                        CommentFixError::State(format!("{} unwritable: {error}", facts.relative))
                    })?;
            }
        }
        if !config.dry_run && dirty {
            let pre_hash = common_core::hash::blake3_hex(facts.text.as_bytes());
            let post_hash = common_core::hash::blake3_hex(lines.join("\n").as_bytes());
            for receipt in &mut file_receipts {
                receipt.pre_hash.clone_from(&pre_hash);
                receipt.post_hash.clone_from(&post_hash);
                append_receipt(state_dir, receipt)?;
            }
        }
    }
    if !config.dry_run {
        write_drafts(state_dir, &drafts)?;
    }
    report.fixed = fixed.into_iter().collect();
    report.drafts = drafts;
    let touched: BTreeSet<&str> = report
        .fixed
        .iter()
        .map(String::as_str)
        .chain(drafted_files.iter().map(String::as_str))
        .collect();
    report.clean = report.files_seen.saturating_sub(touched.len());
    report.converged = report.fixed.is_empty();
    Ok(report)
}

/// Revert applied comment repairs in reverse journal order: exact
/// pre-image lines return only where the post image is still live.
/// Already-reverted rows and human edits are skipped with notes.
pub fn revert_comment_fix(
    root: &Path,
    state_dir: &Path,
) -> Result<CommentRevertReport, CommentFixError> {
    if !root.is_dir() {
        return Err(CommentFixError::RootMissing(root.display().to_string()));
    }
    common_core::io::ensure_dir(state_dir)
        .map_err(|error| CommentFixError::State(format!("state dir unreachable: {error}")))?;
    let mut report = CommentRevertReport::default();
    let receipts = read_receipts(state_dir);
    let reverted_ids: BTreeSet<&str> = receipts
        .iter()
        .filter(|row| row.class == "comment-revert")
        .map(|row| row.note.as_str())
        .collect();
    let mut by_file: BTreeMap<&str, Vec<&CommentReceipt>> = BTreeMap::new();
    for receipt in receipts.iter().rev() {
        if receipt.class == "comment-revert" || reverted_ids.contains(receipt.id.as_str()) {
            continue;
        }
        by_file
            .entry(receipt.file.as_str())
            .or_default()
            .push(receipt);
    }
    for (file, rows) in &by_file {
        let path = root.join(file);
        let Ok(text) = std::fs::read_to_string(&path) else {
            report.warnings.push(format!("{file} missing; skipped"));
            for receipt in rows {
                report.skipped.push(receipt.id.clone());
            }
            continue;
        };
        let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
        let mut restored = false;
        for receipt in rows {
            if let Some(start) = find_run(&lines, &receipt.post_lines) {
                if swap_doc_lines(&mut lines, start, &receipt.post_lines, &receipt.pre_lines) {
                    restored = true;
                }
            } else {
                report.warnings.push(format!(
                    "{file}:{} changed since the repair; kept live bytes",
                    receipt.symbol
                ));
                report.skipped.push(receipt.id.clone());
            }
        }
        if restored {
            let pre_hash = common_core::hash::blake3_hex(text.as_bytes());
            let next = lines.join("\n");
            common_core::io::write_atomic(&path, next.as_bytes())
                .map_err(|error| CommentFixError::State(format!("{file} unwritable: {error}")))?;
            let post_hash = common_core::hash::blake3_hex(next.as_bytes());
            for receipt in rows {
                if report.skipped.iter().any(|id| id == &receipt.id) {
                    continue;
                }
                append_receipt(
                    state_dir,
                    &CommentReceipt {
                        id: format!("revert-{}", receipt.id),
                        file: (*file).to_string(),
                        symbol: receipt.symbol.clone(),
                        class: "comment-revert".to_string(),
                        pre_doc: receipt.post_doc.clone(),
                        post_doc: receipt.pre_doc.clone(),
                        pre_lines: receipt.post_lines.clone(),
                        post_lines: receipt.pre_lines.clone(),
                        pre_hash: pre_hash.clone(),
                        post_hash: post_hash.clone(),
                        model_verdict: None,
                        rule: receipt.rule.clone(),
                        note: receipt.id.clone(),
                    },
                )?;
            }
            report.reverted.push((*file).to_string());
        }
    }
    report.reverted.sort_unstable();
    report.reverted.dedup();
    Ok(report)
}
