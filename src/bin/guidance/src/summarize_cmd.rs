//! `summarize` command (M5.7): background comment-summary pass over the
//! workspace. Opt-in only; the query path never calls a model.

use std::path::{Path, PathBuf};

use guidance_core::config::ProjectConfig;
use guidance_core::model_lanes::LaneGate;

/// Any regular file under `dir` counts as work; traversal never
/// follows symlinked dirs and never throws.
fn walk_has_files(dir: &Path) -> bool {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .symlink_metadata()
                .is_ok_and(|meta| meta.file_type().is_dir())
            {
                stack.push(path);
            } else if path.is_file() {
                return true;
            }
        }
    }
    false
}

/// Outcome totals for one `summarize` run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SummaryReport {
    /// Files visited.
    pub files: usize,
    /// Nodes summarized this run.
    pub summarized: usize,
    /// Nodes skipped on a matching cache entry.
    pub cached: usize,
    /// Nodes that failed validation or transport.
    pub failed: usize,
    /// Nodes the model backend could not serve.
    pub unavailable: usize,
    /// Coverage gaps recorded.
    pub gaps: usize,
    /// Files whose pass failed (logged, run continues).
    pub files_failed: usize,
}

/// Run the background summary pass over `src_dirs`: parse changed files
/// once, skip cached nodes, summarize the rest through the background
/// lane, and persist sidecars plus the DB projection. Reads the generative
/// role from `cfg`; a disabled or unconfigured role is an error when
/// there is work, never a silent skip. An empty file set succeeds
/// without a model (nothing to call).
pub async fn run_summarize(
    workspace: &Path,
    json_dir: &Path,
    db_path: &str,
    src_dirs: &[PathBuf],
    cfg: &ProjectConfig,
    verbose: bool,
) -> Result<SummaryReport, String> {
    use guidance_core::sync_engine::guidance_json_path;
    let has_work = src_dirs.iter().any(|dir| {
        if !dir.is_dir() {
            return false;
        }
        walk_has_files(dir)
    });
    if !has_work {
        return Ok(SummaryReport::default());
    }
    let Some(resolved) = guidance_core::config::generative_endpoint(cfg) else {
        return Err(
            "generative model is not configured; enable a provider and set models.default (e.g. providers.llama + models.default = \"llama:code\")"
                .to_string(),
        );
    };
    let config = fluent_llm::protocol::LlmConfig::new()
        .api_url(resolved.base_url)
        .model(resolved.model)
        .timeout(resolved.timeout)
        .build();
    let client = fluent_llm::client::LlmClient::with_config(config);
    let db = guidance_core::query::search_db::GuidanceSearchDb::open(Path::new(db_path))
        .map_err(|error| format!("cannot open index at {db_path}: {error}"))?;
    let known: std::collections::HashMap<String, String> = db
        .list_files()
        .map_err(|error| format!("list files: {error}"))?
        .into_iter()
        .map(|file| (file.absolute_path, file.id))
        .collect();
    let gate = LaneGate::with_defaults();
    let mut pass =
        guidance_core::summary::SummaryPass::new(&client, client.model().to_string(), &gate, &db);
    let mut report = SummaryReport::default();
    for src_dir in src_dirs {
        if !src_dir.is_dir() {
            continue;
        }
        let selection = guidance_core::selection::FileSelection {
            workspace_root: workspace.to_path_buf(),
            include_fixtures: false,
            roots: vec![src_dir.clone()],
            include_globs: Vec::new(),
            exclude_globs: Vec::new(),
            extra_skip_dirs: Vec::new(),
            honor_gitignore: true,
            max_bytes_override: None,
        };
        let mut diag = guidance_core::selection::ScanDiagnostics::default();
        let files = guidance_core::selection::select_files(&selection, &mut diag)
            .map_err(|error| format!("selection failed: {error}"))?;
        for selected in files {
            if selected.kind == guidance_core::search_types::FileKind::Image {
                continue;
            }
            let text = match std::fs::read_to_string(&selected.path) {
                Ok(text) => text,
                Err(_) => {
                    report.files_failed += 1;
                    continue;
                }
            };
            let Some(file_id) = known.get(&selected.path.to_string_lossy().into_owned()) else {
                continue;
            };
            let Some(sidecar) = guidance_json_path(&selected.path, &selected.root, json_dir) else {
                // No mirror mapping: the file escapes its root, so
                // there is nothing to summarize into.
                continue;
            };
            let input = guidance_core::summary::SummaryFileInput {
                file_id,
                text: &text,
                format: &selected.format,
            };
            match pass.summarize_file(&input, &sidecar).await {
                Ok(outcome) => {
                    if verbose && (outcome.summarized > 0 || outcome.failed > 0) {
                        eprintln!(
                            "summarize {}: {} summarized, {} cached, {} failed, {} unavailable, {} gaps",
                            selected.relative,
                            outcome.summarized,
                            outcome.cached,
                            outcome.failed,
                            outcome.unavailable,
                            outcome.gaps.len(),
                        );
                    }
                    report.files += 1;
                    report.summarized += outcome.summarized;
                    report.cached += outcome.cached;
                    report.failed += outcome.failed;
                    report.unavailable += outcome.unavailable;
                    report.gaps += outcome.gaps.len();
                }
                Err(error) => {
                    eprintln!("summarize failed for {}: {error}", selected.relative);
                    report.files_failed += 1;
                }
            }
        }
    }
    // Refresh the generation marker over the new sidecar headers so the
    // next sync reads them as current instead of rebuilding the index.
    // Markers live in the guidance directory, not beside the DB.
    let json_src = json_dir.join("src");
    if json_src.is_dir() {
        let generation = guidance_core::index_generation::generation_of(&json_src);
        let db_file = if Path::new(db_path).is_absolute() {
            PathBuf::from(db_path)
        } else {
            workspace.join(db_path)
        };
        let guidance_abs = if json_dir.is_absolute() {
            json_dir.to_path_buf()
        } else {
            workspace.join(json_dir)
        };
        let legacy_dir = db_file
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
        let index_dir =
            guidance_core::index_generation::resolve_index_dir(&guidance_abs, &legacy_dir);
        if let Err(error) =
            guidance_core::index_generation::write_generation(&index_dir, &generation)
        {
            eprintln!("warning: generation marker not written: {error}");
        }
    }
    Ok(report)
}
