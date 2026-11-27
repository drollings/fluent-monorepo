//! `index` command (P5): thin shell over the P2 incremental pipeline.
//!
//! Path-scoped indexing only — diff, extract, embed, and commit live in
//! `guidance-core` (`SyncEngine::gen_scoped`); this module parses flags and
//! renders counts. Failure is stored data: per-file failures are counted,
//! never thrown.

use std::path::{Path, PathBuf};
use std::time::Instant;

use guidance_core::graph_index::GraphIndex;
use guidance_core::query::ingest::{tree_sitter_format, LazyNlp};
use guidance_core::query::search_db::GuidanceSearchDb;
use guidance_core::search_types::FileKind;
use guidance_core::selection::{select_files, FileSelection, ScanDiagnostics, SelectedFile};
use guidance_core::sync_engine::SyncEngine;

/// Run the `index` command over `path` (file or directory; defaults to the
/// workspace). Prints counts and returns `(generated, failed)`.
pub fn cmd_index(
    workspace: &str,
    json_dir: &str,
    path: Option<&str>,
    force: bool,
) -> (usize, usize) {
    match run_index(workspace, json_dir, path) {
        Ok((generated, failed)) => {
            let target = path.unwrap_or(workspace);
            if force {
                println!("Indexed {target} (force): {generated} generated, {failed} failed");
            } else {
                println!("Indexed {target}: {generated} generated, {failed} failed");
            }
            (generated, failed)
        }
        Err(message) => {
            eprintln!("error: {message}");
            std::process::exit(1);
        }
    }
}

/// Execute path-scoped indexing (testable; no printing, no process exit).
pub fn run_index(
    workspace: &str,
    json_dir: &str,
    path: Option<&str>,
) -> Result<(usize, usize), String> {
    let workspace_path = PathBuf::from(workspace);
    let guidance_dir = PathBuf::from(json_dir);
    if !workspace_path.is_dir() {
        return Err(format!("workspace not found: {workspace}"));
    }
    // Targets resolve against the workspace, never the process CWD:
    // the CLI default PATH (".") and bare relative scopes would
    // otherwise escape into whatever tree invoked the binary (a full
    // sidecar sweep of the wrong tree). Absolute targets pass through.
    let target = match path {
        None => workspace_path.clone(),
        Some(p) => {
            let raw = PathBuf::from(p);
            let joined = if raw.is_absolute() {
                raw
            } else {
                workspace_path.join(raw)
            };
            joined
                .components()
                .filter(|c| *c != std::path::Component::CurDir)
                .collect()
        }
    };
    if !target.exists() {
        return Err(format!("path not found: {}", target.display()));
    }
    common_core::ensure_dir_or_panic(&guidance_dir);
    // Sidecars mirror their source root: resolve the target against the
    // configured source roots, so a workspace-root engine never nests
    // `src/` twice (`guidance_dir/src/src/...`). Unconfigured
    // workspaces share `default_source_roots` with `sync` (members,
    // else `./src`, else the workspace) instead of falling back to
    // the bare workspace root — one doctrine, no doubled segments.
    let cfg = guidance_core::config::load_config(&workspace_path).unwrap_or_default();
    let src_dirs: Vec<PathBuf> = if cfg.src_dirs.is_empty() {
        guidance_core::read::project_map::default_source_roots(&workspace_path)
    } else {
        cfg.src_dirs
            .iter()
            .map(|dir| workspace_path.join(dir))
            .collect()
    };
    if target == workspace_path {
        let mut generated = 0usize;
        let mut failed = 0usize;
        for src_dir in &src_dirs {
            if !src_dir.is_dir() {
                continue;
            }
            let mut engine = SyncEngine::new(guidance_dir.clone(), src_dir.clone());
            let (done_count, fail) = engine
                .gen_scoped(src_dir)
                .map_err(|error| format!("index failed: {error}"))?;
            generated += done_count;
            failed += fail;
        }
        return Ok((generated, failed));
    }
    let root = src_dirs
        .iter()
        .find(|dir| {
            target.starts_with(dir)
                || guidance_core::sync_engine::absolute_or(target.clone())
                    .starts_with(guidance_core::sync_engine::absolute_or((*dir).clone()))
        })
        .cloned()
        .unwrap_or_else(|| workspace_path.clone());
    let mut engine = SyncEngine::new(guidance_dir, root);
    engine
        .gen_scoped(&target)
        .map_err(|error| format!("index failed: {error}"))
}

/// Fragment-ingestion counts (stored data, never thrown).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FragmentIngestStats {
    /// Files ingested into the fragment index (FTS + lemmas; embeddings skipped without
    /// a configured backend).
    pub files: usize,
    /// Files skipped because the committed fragment row is unchanged
    /// (size + mtime match; embedded when a backend is configured).
    pub skipped_unchanged: usize,
    /// Fragments written.
    pub fragments: usize,
    /// Image files discovered + kind-tagged but skipped (text-only parity,
    /// Gate 0 §5; a VL backend is P6+ work).
    pub skipped_images: usize,
    /// Documentation files skipped by fragment ingest (doc cards own them).
    pub skipped_docs: usize,
    /// Files that failed to read or ingest (stored count, run continues).
    pub failed: usize,
    /// Absolute paths ingested this run (seeds for dependent propagation).
    pub changed: Vec<String>,
    /// Absolute paths purged this run (in the index but missing on disk).
    pub deleted: Vec<String>,
    /// Dependents of the purged paths, resolved while their graph rows
    /// still existed (extra propagation seeds for the caller — the
    /// post-purge closure cannot expand deleted seeds, so without this
    /// the dependents of a deletion would silently miss re-processing).
    pub deleted_dependents: Vec<String>,
    /// Changed files whose committed interface moved (new, deleted, or
    /// rehashed symbols): the only seeds whose dependents re-process.
    /// Missing stored rows fail open toward regeneration.
    pub sig_moved: Vec<String>,
    /// Changed files defining macros: syntactic edges are unreliable, so
    /// their package re-processes conservatively.
    pub macro_moved: Vec<String>,
}

/// Index-only sync: fragment-index refresh without member-gen,
/// fix waves, or dependent sidecar regen. Reuses the exact
/// incremental ingest plus the generation/fingerprint stamp, so a
/// converged tree is a stat-only no-op in seconds. Skips: sidecar
/// member generation, the fix loop, dependent propagation (their
/// sidecars reconverge on the next full sync), summaries, and the
/// embed backfill. `--embed` callers and vector coverage still go
/// through a full sync; the vector-less warning below names files
/// that need it.
pub fn cmd_sync_index_only(
    workspace: &str,
    json_dir: &str,
    db_path: &str,
    verbose: bool,
) -> Result<(), String> {
    use std::time::Instant;
    let started = Instant::now();
    let workspace_path = PathBuf::from(workspace);
    let guidance_path = PathBuf::from(json_dir);
    let db_file = if Path::new(db_path).is_absolute() {
        PathBuf::from(db_path)
    } else {
        workspace_path.join(db_path)
    };
    let src_dirs: Vec<PathBuf> = {
        let cfg = crate::load_project_config(&workspace_path);
        if cfg.src_dirs.is_empty() {
            guidance_core::read::project_map::default_source_roots(&workspace_path)
        } else {
            crate::src_dirs_from_config_with(&workspace_path, &cfg)
        }
    };
    let existing_dirs: Vec<PathBuf> = src_dirs.into_iter().filter(|dir| dir.exists()).collect();
    if existing_dirs.is_empty() {
        return Err("no configured source roots exist".to_string());
    }
    // One incremental ingest: fingerprint-gated files only, purge
    // for files missing on disk, FTS merge on bulk passes.
    let stats = ingest_workspace_fragments(&db_file, &workspace_path, &existing_dirs)?;
    // Tree fingerprint over the post-ingest tree; a converged tree
    // spends one fingerprint comparison here and nothing else.
    let tree_fingerprint = GuidanceSearchDb::open(&db_file)
        .map(|db| guidance_core::index_generation::tree_fingerprint(&db))
        .unwrap_or_default();
    let legacy_dir = db_file
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let index_dir = guidance_core::index_generation::resolve_index_dir(&guidance_path, &legacy_dir);
    if !tree_fingerprint.is_empty() {
        guidance_core::index_generation::write_fingerprint(&index_dir, &tree_fingerprint)
            .map_err(|error| format!("fingerprint marker not written: {error}"))?;
    }
    // Fragment vector ANN stays converged: rebuild when missing,
    // otherwise serve. Never fails the run.
    match GuidanceSearchDb::open(&db_file).and_then(|db| {
        db.ensure_fragment_hnsw_built()
            .map(|built| (built, db.fragment_hnsw_len()))
    }) {
        Ok((true, points)) if verbose => {
            println!("sync: fragment HNSW ready ({points} points)");
        }
        Err(error) => {
            eprintln!("warning: fragment HNSW build skipped: {error}");
        }
        Ok(_) => {}
    }
    // Index-final stamp: generation covers sidecar headers plus
    // schema versions, so the next read refuses a mixed pair
    // instead of serving it. Unchanged sidecars re-stamp the same
    // value, keeping the marker truthful at zero cost.
    let json_src = guidance_path.join("src");
    let generation = guidance_core::index_generation::generation_of(&json_src);
    guidance_core::index_generation::write_generation(&index_dir, &generation)
        .map_err(|error| format!("generation marker not written: {error}"))?;
    println!(
        "Indexed {} files ({} fragments, {} unchanged skipped, {} failed) in {:.1}s",
        stats.files,
        stats.fragments,
        stats.skipped_unchanged,
        stats.failed,
        started.elapsed().as_secs_f64(),
    );
    Ok(())
}

/// Absolute paths the selection yielded (every kind, including skipped
/// images — presence on disk is what matters, not ingestibility).
fn selected_paths(files: &[SelectedFile]) -> std::collections::HashSet<String> {
    files
        .iter()
        .map(|f| f.path.to_string_lossy().into_owned())
        .collect()
}

/// One file's commit inputs: everything the serial commit consumes
/// after the parallel parse (records stay on the calling thread).
struct PendingFile {
    /// File kind for the writer and the prose lemmatizer gate.
    kind: FileKind,
    /// Stored file record for the writer and graph persist.
    record: guidance_core::query::search_db::FileRecord,
    /// Whether the file defines macros (dependent expansion).
    defines_macros: bool,
}

/// One file's parse input: everything the tree-sitter parse needs,
/// nothing the commit needs (records stay on the calling thread).
pub struct ParseJob {
    /// Stable file id (also the error identity).
    pub file_id: String,
    /// Workspace-relative path (module-fragment attribution).
    pub relative_path: String,
    /// Owned source text plus format/kind routing.
    pub source: guidance_core::extractor::ExtractSource,
    /// Chunking widths (resolved once per file, like the serial loop).
    pub chunk_options: guidance_core::extractor::ChunkOptions,
}

/// One file's parse output: fragments with the module fragment
/// appended, plus the harvest and blocks the commit consumes.
pub struct ParseOutput {
    /// Item chunks with the module fragment appended (serial order).
    pub fragments: Vec<guidance_core::extractor::PreparedFragment>,
    /// Graph inputs from the same parse (no second parse downstream).
    pub harvest: guidance_core::extractor::code::HarvestedFile,
    /// Comment scopes mapped to fragments at commit.
    pub blocks: Vec<guidance_core::ast_parser::CommentBlock>,
    /// Wall time of this file's parse (feeds the per-file slow line).
    pub parse_ms: u128,
}

/// Parse every job on worker threads, commit nothing. Output order
/// matches input order, so the serial commit loop stays untouched;
/// per-file failures carry `(file_id, reason)` for the caller's
/// existing per-file handling. One parser per thread (tree-sitter
/// parsers are single-threaded); the SQLite commit stays on the
/// calling thread, which alone writes.
pub fn parse_files_parallel(jobs: Vec<ParseJob>) -> Vec<Result<ParseOutput, (String, String)>> {
    if jobs.is_empty() {
        return Vec::new();
    }
    let workers = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(4)
        .max(1);
    let chunk = jobs.len().div_ceil(workers).max(1);
    // Pre-sized slots keep input order regardless of finish order.
    let slots: Vec<_> = (0..jobs.len())
        .map(|_| std::sync::Mutex::new(None))
        .collect();
    std::thread::scope(|scope| {
        for (chunk_index, piece) in jobs.chunks(chunk).enumerate() {
            let base = chunk_index * chunk;
            let slots = &slots;
            scope.spawn(move || {
                let mut parser = guidance_core::ast_parser::AstParser::new();
                for (offset, job) in piece.iter().enumerate() {
                    let job_start = std::time::Instant::now();
                    let mut output = parse_one_job(&mut parser, job);
                    if let Ok(parsed) = output.as_mut() {
                        parsed.parse_ms = job_start.elapsed().as_millis();
                    }
                    *slots[base + offset].lock().expect("slot") = Some(output);
                }
            });
        }
    });
    slots
        .into_iter()
        .map(|slot| slot.into_inner().expect("slot").expect("filled"))
        .collect()
}

/// Single-file parse through the shared extractor (the serial loop's
/// exact parse half: one extract pass plus the module fragment).
fn parse_one_job(
    parser: &mut guidance_core::ast_parser::AstParser,
    job: &ParseJob,
) -> Result<ParseOutput, (String, String)> {
    let fail = |reason: String| (job.file_id.clone(), reason);
    let (mut fragments, harvest, blocks) =
        guidance_core::index_pipeline::prepare_fragments(parser, &job.source, job.chunk_options)
            .map_err(|error| fail(error.to_string()))?;
    if let Some(module) = guidance_core::extractor::code::module_fragment_for(
        &job.file_id,
        &job.relative_path,
        &blocks,
    ) {
        fragments.push(module);
    }
    Ok(ParseOutput {
        fragments,
        harvest,
        blocks,
        // Timed by the driver around this call (one worker per file).
        parse_ms: 0,
    })
}

/// Ingest selected files into the fragment index (FTS5 + lemmas; L3
/// vectors arrive via item chunks). NLP runs for natural-language files only.
pub fn ingest_workspace_fragments(
    db_path: &Path,
    workspace: &Path,
    src_dirs: &[PathBuf],
) -> Result<FragmentIngestStats, String> {
    let db = GuidanceSearchDb::open(db_path)
        .map_err(|error| format!("cannot open index at {}: {error}", db_path.display()))?;
    // Rule-lemmatizer pipeline (no model): L2 inflections collapse at
    // index time at zero embedding cost. Built lazily on the first
    // file that actually ingests — fully-skipped syncs never pay it.
    let nlp = LazyNlp::new();
    // Whole-file embeddings belong to the item-chunk pipeline; the live
    // writer's text exceeds the embed server batch and looped forever.
    let mut stats = FragmentIngestStats::default();
    // Accumulated phase time, reported once by `GUIDANCE_PROFILE=1`.
    let mut t_select = 0u128;
    let mut t_freshness = 0u128;
    let mut t_read = 0u128;
    let mut t_ingest = 0u128;
    let mut t_parse = 0u128;
    let mut t_graph = 0u128;
    // Parse runs on worker threads behind the single committing
    // writer (see `parse_files_parallel`): no shared parser lives
    // here, and only this thread touches the database.
    // Every path selection yields, across all src dirs: presence on disk
    // is what the deleted purge below diffs against (images included —
    // they exist even though they never ingest). A root may be a single
    // file (the `sync --file` scope) or a directory; missing roots stay
    // skipped, and the purge is scoped per root so a file root never
    // dooms the files beside it.
    let mut present: std::collections::HashSet<String> = std::collections::HashSet::new();
    // One fingerprint scan for the whole pass: per-file probes cost a
    // round-trip each (seconds on thousand-file trees). An empty map on
    // read failure keeps the old fail-open: everything re-ingests.
    let fingerprints = {
        let bulk_start = Instant::now();
        let map = db.all_fragment_freshness().unwrap_or_default();
        t_freshness += bulk_start.elapsed().as_millis();
        map
    };
    for src_dir in src_dirs {
        if !src_dir.exists() {
            continue;
        }
        let selection = FileSelection {
            workspace_root: workspace.to_path_buf(),
            include_fixtures: false,
            roots: vec![src_dir.clone()],
            include_globs: Vec::new(),
            exclude_globs: Vec::new(),
            extra_skip_dirs: Vec::new(),
            honor_gitignore: true,
            max_bytes_override: None,
        };
        let mut diag = ScanDiagnostics::default();
        let select_start = Instant::now();
        let files = select_files(&selection, &mut diag)
            .map_err(|error| format!("selection failed: {error}"))?;
        t_select += select_start.elapsed().as_millis();
        present.extend(selected_paths(&files));
        // Bounded parse waves behind the single committing writer:
        // each chunk parses files on worker threads, then commits
        // them serially in file order. Chunk size follows the
        // pipeline wave bound, so one bulk pass never holds the whole
        // tree parsed at once.
        for file_chunk in files.chunks(guidance_core::index_pipeline::INDEX_WAVE_FILES.max(1)) {
            // Phase A (serial): gate + read + record per file, collect
            // parse jobs. Skips and failures behave exactly like the
            // old inline loop (same counters, same messages).
            let mut pending: Vec<PendingFile> = Vec::new();
            let mut jobs: Vec<ParseJob> = Vec::new();
            for selected in file_chunk {
                // Index markers are never content: the generation and
                // fingerprint markers live in the guidance directory by
                // design, and ingesting them would re-index a bookkeeping
                // write on every run.
                if selected
                    .path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        name == guidance_core::index_generation::GENERATION_FILE
                            || name == guidance_core::index_generation::FINGERPRINT_FILE
                    })
                {
                    continue;
                }
                if selected.kind == FileKind::Image {
                    stats.skipped_images += 1;
                    continue;
                }
                // Change gate: an unchanged file keeps its committed row —
                // skip the read + lemmatize + upsert entirely. Fingerprints
                // load once per pass (one scan, not one probe per file).
                let file_id = selected.path.to_string_lossy().into_owned();
                let freshness_start = Instant::now();
                let unchanged = match fingerprints.get(&file_id) {
                    Some(fresh) => {
                        fresh.size_bytes == selected.size_bytes
                            && fresh.last_modified_time == selected.modified_ms
                    }
                    None => false,
                };
                t_freshness += freshness_start.elapsed().as_millis();
                if unchanged {
                    stats.skipped_unchanged += 1;
                    continue;
                }
                let read_start = Instant::now();
                let text = match std::fs::read_to_string(&selected.path) {
                    Ok(text) => text,
                    Err(_) => {
                        t_read += read_start.elapsed().as_millis();
                        stats.failed += 1;
                        continue;
                    }
                };
                let format = selected
                    .path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .unwrap_or("")
                    .to_string();
                let absolute_path = selected.path.to_string_lossy().into_owned();
                let defines_macros = guidance_core::invalidation::defines_macros(&text);
                let record = guidance_core::query::search_db::FileRecord {
                    id: file_id,
                    absolute_path: absolute_path.clone(),
                    relative_path: selected.relative.clone(),
                    root_path: workspace.to_string_lossy().into_owned(),
                    size_bytes: selected.size_bytes,
                    last_modified_time: selected.modified_ms,
                    // Stored source hash for the member-JSON clock gate (the
                    // ambiguity-window tiebreak reads it back next sync).
                    // Free: the bytes are already in hand — no extra read.
                    content_hash: Some(common_core::hash::sha256_hex(text.as_bytes())),
                    kind: Some(selected.kind.as_str().to_string()),
                    format,
                    index_status: Some("indexed".to_string()),
                    fail_count: 0,
                    last_error: None,
                };
                t_read += read_start.elapsed().as_millis();
                // One extract pass per file: item chunks, comment blocks, and
                // graph inputs share a single parse (never a second parser).
                let source_format = tree_sitter_format(&record.format)
                    .unwrap_or(record.format.as_str())
                    .to_string();
                let source = guidance_core::extractor::ExtractSource {
                    file_id: record.id.clone(),
                    text,
                    format: source_format,
                    kind: selected.kind,
                };
                let chunk_options =
                    match guidance_core::extractor::ChunkOptions::resolve(None, None) {
                        Ok(options) => options,
                        Err(error) => {
                            eprintln!("prepare failed for {}: {error}", record.absolute_path);
                            stats.failed += 1;
                            continue;
                        }
                    };
                jobs.push(ParseJob {
                    file_id: record.id.clone(),
                    relative_path: record.relative_path.clone(),
                    source,
                    chunk_options,
                });
                pending.push(PendingFile {
                    kind: selected.kind,
                    record,
                    defines_macros,
                });
            }
            // Phase B (parallel): tree-sitter parse + chunk per file.
            // Chunk wall time lands on the new parse line; per-file
            // parse times ride the unchanged ingest total below, so the
            // old sum keeps its meaning (parse + commit per file).
            let parse_start = Instant::now();
            let parsed = parse_files_parallel(jobs);
            let parse_ms = parse_start.elapsed().as_millis();
            t_parse += parse_ms;
            // Phase C (serial, in file order): the old commit tail
            // verbatim — per-file replace scope, graph persist with
            // rollback, stats, and the sig gate.
            for (pending, result) in pending.into_iter().zip(parsed) {
                let PendingFile {
                    kind,
                    record,
                    defines_macros,
                } = pending;
                let (fragments, harvest, blocks, file_parse_ms) = match result {
                    Ok(output) => (
                        output.fragments,
                        output.harvest,
                        output.blocks,
                        output.parse_ms,
                    ),
                    Err((_, reason)) => {
                        eprintln!("prepare failed for {}: {reason}", record.absolute_path);
                        stats.failed += 1;
                        continue;
                    }
                };
                let commit_start = Instant::now();
                // Spacy pays off on prose, not code: whole-file lemmatization
                // cost seconds per source file and only added punctuation.
                let nlp_for_file = if kind == FileKind::Text {
                    nlp.get()
                } else {
                    None
                };
                let before: Vec<(String, String)> = db
                    .symbols_for_file(&record.id)
                    .map(|rows| {
                        rows.into_iter()
                            // Module fragments carry comments, not interfaces:
                            // their appearance must not expand dependents.
                            .filter(|row| !row.symbol_id.ends_with("#$file"))
                            .map(|row| (row.symbol_id, row.interface_hash))
                            .collect()
                    })
                    .unwrap_or_default();
                match guidance_core::query::writer::FragmentWriter::write_items(
                    &db,
                    &record,
                    kind,
                    &fragments,
                    &blocks,
                    &[],
                    nlp_for_file,
                    guidance_core::query::writer::VectorPolicy::Optional,
                ) {
                    Ok(count) => {
                        let file_ms = file_parse_ms + commit_start.elapsed().as_millis();
                        t_ingest += file_ms;
                        if crate::profile::enabled() && file_ms >= 50 {
                            eprintln!(
                                "[profile] slow ingest {}: {} ms ({} bytes, {:?}, {} fragments)",
                                record.relative_path, file_ms, record.size_bytes, kind, count
                            );
                        }
                        let graph_start = Instant::now();
                        // Persist the file's graph inputs from the same pass
                        // (changed files only — unchanged files keep their
                        // committed rows via the gate above). A graph-write
                        // failure rolls the fragment rows back so the next
                        // sync re-ingests the file instead of going stale.
                        let symbols: Vec<(String, Vec<String>)> = harvest
                            .symbols
                            .iter()
                            .map(|symbol| {
                                (
                                    symbol.name.clone().unwrap_or_default(),
                                    symbol.calls.clone(),
                                )
                            })
                            .collect();
                        if let Err(error) =
                            db.replace_file_graph(&record.absolute_path, &harvest.imports, &symbols)
                        {
                            eprintln!("graph persist failed for {}: {error}", record.absolute_path);
                            let _ = db.delete_file(&record.id);
                            t_graph += graph_start.elapsed().as_millis();
                            stats.failed += 1;
                            continue;
                        }
                        t_graph += graph_start.elapsed().as_millis();
                        stats.files += 1;
                        stats.fragments += count;
                        stats.changed.push(record.absolute_path.clone());
                        let after: Vec<(String, String)> = db
                            .symbols_for_file(&record.id)
                            .map(|rows| {
                                rows.into_iter()
                                    .filter(|row| !row.symbol_id.ends_with("#$file"))
                                    .map(|row| (row.symbol_id, row.interface_hash))
                                    .collect()
                            })
                            .unwrap_or_default();
                        // Sig gate: only interface moves expand to dependents.
                        // Missing stored rows (new or legacy files) fail open
                        // toward regeneration, never toward a silent skip.
                        if before.is_empty()
                            || guidance_core::invalidation::file_sig_changed(&before, &after)
                        {
                            stats.sig_moved.push(record.absolute_path.clone());
                        }
                        if defines_macros {
                            stats.macro_moved.push(record.absolute_path.clone());
                        }
                    }
                    Err(error) => {
                        eprintln!("commit failed for {}: {error}", record.absolute_path);
                        t_ingest += file_parse_ms + commit_start.elapsed().as_millis();
                        stats.failed += 1;
                    }
                }
            }
        }
    }
    // Deleted purge: rows under the selection roots but missing on disk
    // go stale with no other signal (no fingerprint can fire for a file
    // that is gone). Reuses the fragment deleter — never a second one —
    // which also drops the file's graph rows. Dependents of the doomed
    // set are resolved BEFORE purging: the purge drops the graph rows
    // the dependents closure traverses, so a post-purge hydration cannot
    // expand deleted seeds (their dependents would silently miss
    // re-processing). The resolved dependents join the caller's seed set
    // via `deleted_dependents`; the doomed paths themselves stay in
    // `deleted` for sidecar removal.
    let purge_start = Instant::now();
    let mut doomed: Vec<(String, String)> = Vec::new();
    match db.list_files() {
        Ok(rows) => {
            for row in rows {
                let under_scope = src_dirs
                    .iter()
                    .any(|dir| Path::new(&row.absolute_path).starts_with(dir));
                if under_scope && !present.contains(&row.absolute_path) {
                    doomed.push((row.id, row.absolute_path));
                }
            }
        }
        Err(error) => {
            eprintln!("deleted scan failed: {error}");
        }
    }
    if !doomed.is_empty() {
        let doomed_paths: Vec<String> = doomed.iter().map(|(_, path)| path.clone()).collect();
        let roots: Vec<String> = src_dirs
            .iter()
            .map(|dir| dir.to_string_lossy().into_owned())
            .collect();
        let pre = affected_for_sync(&db, &stats.changed, &doomed_paths, &roots);
        let doomed_set: std::collections::HashSet<&str> =
            doomed_paths.iter().map(String::as_str).collect();
        stats.deleted_dependents = pre
            .into_iter()
            .filter(|path| !doomed_set.contains(path.as_str()))
            .collect();
        for (id, path) in &doomed {
            if db.delete_file(id).is_ok() {
                stats.deleted.push(path.clone());
            }
        }
    }
    let t_purge = purge_start.elapsed().as_millis();
    // Segment merge is meaningful only after a bulk pass; a 1-file
    // refresh should not pay a whole-index merge.
    if stats.files >= 64 {
        if let Err(error) = db.optimize_fts() {
            eprintln!("warning: fts optimize failed: {error}");
        }
    }
    // Vector-less commit tripwire: status rows claiming `ready`
    // while their fragment rows carry no vector. Re-ingesting
    // without an embedding backend (or any writer bug) lands here;
    // the embed backfill re-selects these files, but the coverage
    // numbers lie until it runs — so name them loudly instead.
    // Fail-open: a scan failure never fails the ingest itself.
    match db.files_with_stale_ready_vectors() {
        Ok(stale) if !stale.is_empty() => {
            let shown: Vec<&str> = stale.iter().take(10).map(String::as_str).collect();
            eprintln!(
                "warning: {} file(s) report ready embeddings with no stored vectors ({}); \
                 run `guidance sync --embed` to re-embed",
                stale.len(),
                shown.join(", ")
            );
        }
        Err(error) => {
            eprintln!("warning: stale vector scan failed: {error}");
        }
        Ok(_) => {}
    }
    crate::profile::report("index.ingest.select", t_select);
    crate::profile::report("index.ingest.freshness", t_freshness);
    crate::profile::report("index.ingest.read", t_read);
    crate::profile::report("index.ingest.parse", t_parse);
    crate::profile::report("index.ingest.lemma_db", t_ingest);
    crate::profile::report("index.ingest.graph", t_graph);
    crate::profile::report("index.ingest.purge", t_purge);
    Ok(stats)
}

/// Propagation seeds → affected set over the hydrated graph (the same
/// `dependents_closure` the watch path calls — one traversal, two
/// callers). Seeds are fingerprint-changed files plus files missing on
/// disk; the closure conservatively over-approximates on the correctness
/// axis (over-invalidation costs time, under-invalidation costs silent
/// staleness). Fail-open: when hydration fails, the seeds themselves
/// still re-process — direct changes never silently skip.
pub fn affected_for_sync(
    db: &GuidanceSearchDb,
    changed: &[String],
    deleted: &[String],
    roots: &[String],
) -> Vec<String> {
    let mut seeds: Vec<String> = changed.to_vec();
    seeds.extend(deleted.iter().cloned());
    seeds.sort();
    seeds.dedup();
    if seeds.is_empty() {
        return Vec::new();
    }
    match hydrated_graph(db, roots) {
        Ok(graph) => graph.dependents_closure(&seeds),
        Err(error) => {
            eprintln!("graph hydration failed ({error}); re-processing seeds only");
            seeds
        }
    }
}

/// Row-read the persisted graph inputs into a `GraphIndex` (no file
/// reads, no parsing — the M2 hydrated constructor). Shared by sync
/// propagation and the explain port (one hydration helper, two callers).
pub fn hydrated_graph(db: &GuidanceSearchDb, roots: &[String]) -> Result<GraphIndex, String> {
    GraphIndex::hydrate_from_db(db, roots).map_err(|error| format!("assemble: {error}"))
}

#[cfg(test)]
#[path = "../tests/index_cmd.rs"]
mod tests;
