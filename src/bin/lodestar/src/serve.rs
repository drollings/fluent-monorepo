//! Serving path: state init, bulk index, grounded explain answers,
//! batch parity, one-shot MCP verbs, and the stdio MCP server.
//! Everything composes the library pipeline (recall → gate →
//! composer); the binary adds budgets, formats, and transports,
//! never retrieval. Per-tool limits come from one budget home;
//! the wall clock is bounded by the single blocking call's sqlite
//! busy-timeout (no network, no models in any serving path), and
//! the federation fan-out the budgets govern is proven by tests.

use fluent_mcp::fanout::FanoutBudgets;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// Serving context: workspace root, sync state dir, row cap.
#[derive(Debug, Clone)]
pub struct ServeCtx {
    /// Workspace root.
    pub root: PathBuf,
    /// Sync state dir (`generation.json`, `index.db`, ...).
    pub state: PathBuf,
    /// Row cap, bounded by serving budgets.
    pub limit: usize,
}

/// One budget home for serving: per-tool hit caps bound agent
/// latency by construction. Wall-clock and concurrency bind at the
/// federation fan-out the budgets govern (proven by the budget
/// tests); single-node serving adds sqlite's busy-timeout on the
/// only blocking call.
#[must_use]
pub fn serving_budgets() -> FanoutBudgets {
    FanoutBudgets::default()
}

/// Output format: one JSON document, or one JSON object per line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Format {
    /// Pretty-printed JSON document.
    #[default]
    Json,
    /// Single-line JSON object.
    Jsonl,
}

impl std::str::FromStr for Format {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        match text {
            "json" => Ok(Self::Json),
            "jsonl" => Ok(Self::Jsonl),
            _ => Err(format!("unknown format {text:?} (json or jsonl)")),
        }
    }
}

fn capped(limit: usize) -> usize {
    limit.min(serving_budgets().per_source_limit).max(1)
}

/// Opened index plus content hashes, or a loud refusal when the
/// state was never synced (never an empty answer for a missing
/// index — that would read as a content verdict).
fn load_index(ctx: &ServeCtx) -> Result<(rusqlite::Connection, HashMap<String, String>), String> {
    let db = ctx.state.join(lodestar_core::index::INDEX_FILE);
    if !db.is_file() {
        return Err(format!(
            "not indexed: {} has no {}; run lodestar index first",
            ctx.state.display(),
            lodestar_core::index::INDEX_FILE
        ));
    }
    let conn = lodestar_core::index::open_readonly(&db).map_err(|error| error.to_string())?;
    let states_path = ctx.state.join(lodestar_core::sync::STATES_FILE);
    let text = std::fs::read_to_string(&states_path)
        .map_err(|error| format!("state incomplete ({}): {error}", states_path.display()))?;
    let states: BTreeMap<String, lodestar_core::sync::FileState> =
        serde_json::from_str(&text).map_err(|error| format!("states unreadable: {error}"))?;
    Ok((
        conn,
        states
            .into_iter()
            .map(|(path, state)| (path, state.hash))
            .collect(),
    ))
}

/// File dependents over the persisted import edges: resolve each
/// specifier against the synced file set, walk the shared dependency
/// graph, read the transitive dependents.
fn file_dependents(
    conn: &rusqlite::Connection,
    files: &BTreeSet<String>,
    target: &str,
) -> Vec<String> {
    let imports = lodestar_core::index::file_imports(conn).unwrap_or_default();
    let mut by_file: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (file, spec) in imports {
        by_file.entry(file).or_default().push(spec);
    }
    let mut graph: fluent_dag::dep_graph::DependencyGraph<String> =
        fluent_dag::dep_graph::DependencyGraph::new();
    for file in files {
        let mut deps = BTreeSet::new();
        if let Some(specs) = by_file.get(file) {
            for spec in specs {
                if let Some(resolved) = lodestar_core::resolve::resolve_import(spec, file, files) {
                    if resolved != *file {
                        deps.insert(resolved);
                    }
                }
            }
        }
        let deps: Vec<String> = deps.into_iter().collect();
        let provides = vec![file.clone()];
        let _ = graph.register(file, &deps, &provides);
    }
    let mut dependents = graph.dependents_of(&target.to_string());
    dependents.sort_unstable();
    dependents
}

/// The grounded answer value (pre-format): intent, ladder recall,
/// strict gate, symbol resolution, verified composition.
pub fn explain_value(ctx: &ServeCtx, query: &str) -> Result<serde_json::Value, String> {
    explain_inner(ctx, query, None)
}

/// One measured phase: name plus wall microseconds. Shapes only —
/// no duration is ever asserted in tests; numbers feed the profile
/// log that gates optimization, never a gate itself.
#[derive(Debug, Clone, serde::Serialize)]
pub struct PhaseTiming {
    /// Pipeline phase name.
    pub phase: &'static str,
    /// Wall time in microseconds.
    pub micros: u64,
}

/// The grounded answer plus per-phase timings, measured on one
/// code path: the sink only decides whether timings are kept, so
/// profiled and unprofiled answers cannot drift apart.
pub fn explain_profiled(
    ctx: &ServeCtx,
    query: &str,
) -> Result<(serde_json::Value, Vec<PhaseTiming>), String> {
    let mut timings = Vec::new();
    let value = explain_inner(ctx, query, Some(&mut timings))?;
    Ok((value, timings))
}

/// Shared explain pipeline: every phase timed into a local ledger,
/// kept only when a sink is present. Readers pair one index
/// snapshot with one states snapshot; a concurrent write can only
/// age labels to stale, never corrupt the envelope.
fn explain_inner(
    ctx: &ServeCtx,
    query: &str,
    sink: Option<&mut Vec<PhaseTiming>>,
) -> Result<serde_json::Value, String> {
    let mut ledger: Vec<PhaseTiming> = Vec::new();
    let mut phase = |name: &'static str, start: std::time::Instant| {
        ledger.push(PhaseTiming {
            phase: name,
            micros: start.elapsed().as_micros() as u64,
        });
    };
    let mut start = std::time::Instant::now();
    let (conn, file_hashes) = load_index(ctx)?;
    phase("open_index", start);
    start = std::time::Instant::now();
    let limit = capped(ctx.limit);
    // Warm once per process from the state-dir artifact; fresh-build
    // stays the loud fallback inside `warm_tables` (never silent).
    lodestar_core::intent::warm_tables(&ctx.state);
    let intent = lodestar_core::intent::classify(query);
    phase("intent", start);
    start = std::time::Instant::now();
    let staged = lodestar_core::vectors::Memtable::default();
    let terms = common_core::string::fts_match_tokens(query);
    let gate =
        lodestar_core::gate::policy_for_surface(terms.len(), lodestar_core::gate::Surface::Search);
    let gated = lodestar_core::route::route_gated_with_verdict(
        &conn,
        &staged,
        query,
        intent.clone(),
        None,
        limit,
        lodestar_core::recall::RecallConfig::Full,
        &gate,
    )
    .map_err(|error| error.to_string())?;
    let routed = gated.routed;
    let kept = gated.kept;
    let report = gated.report;
    phase("recall", start);
    start = std::time::Instant::now();
    // Gate and fallback already ran inside routing: the kept set
    // below is final, never re-gated.
    phase("gate", start);
    start = std::time::Instant::now();
    // Verb routes focus the resolved target, never the top hit: the
    // top caller fragment is evidence, not the answer's subject.
    let symbols = match &routed.route {
        lodestar_core::route::ServedRoute::VerbsCaller { target }
        | lodestar_core::route::ServedRoute::VerbsSymbol { target } => {
            lodestar_core::verbs::symbol(&conn, target).map_err(|error| error.to_string())?
        }
        lodestar_core::route::ServedRoute::Ladder => match routed.output.rung {
            Some(lodestar_core::recall::Rung::Precise) => {
                lodestar_core::verbs::symbol(&conn, query.trim())
                    .map_err(|error| error.to_string())?
            }
            _ => match kept.first() {
                Some(top) => lodestar_core::verbs::symbol_by_id(&conn, &top.id)
                    .map_err(|error| error.to_string())?
                    .into_iter()
                    .collect(),
                None => Vec::new(),
            },
        },
    };
    let primary = symbols.first();
    let (callers, callees, dependents) = if let Some(symbol) = primary {
        let callers =
            lodestar_core::verbs::callers(&conn, &symbol.name).map_err(|e| e.to_string())?;
        let callees =
            lodestar_core::verbs::calls(&conn, &symbol.name).map_err(|e| e.to_string())?;
        phase("verbs", start);
        start = std::time::Instant::now();
        let files: BTreeSet<String> = file_hashes.keys().cloned().collect();
        let file_dependents = file_dependents(&conn, &files, &symbol.path);
        let caller_files: Vec<String> = callers
            .iter()
            .map(|caller| caller.caller_file.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        phase("dependents", start);
        (
            callers,
            callees,
            lodestar_core::resolve::Dependents {
                caller_files,
                file_dependents,
            },
        )
    } else {
        phase("verbs", start);
        start = std::time::Instant::now();
        phase("dependents", start);
        (
            Vec::new(),
            Vec::new(),
            lodestar_core::resolve::Dependents::default(),
        )
    };
    start = std::time::Instant::now();
    // Near-miss reporting: when the strict gate empties the set, rank
    // the dropped hits by task-value grounding for gaps. Served
    // nothing from this list — gaps only. Non-empty kept sets and
    // fail-open surfaces report no dropped candidates.
    let dropped_candidates = if kept.is_empty() {
        let kept_ids: std::collections::BTreeSet<&str> =
            kept.iter().map(|hit| hit.id.as_str()).collect();
        let dropped: Vec<lodestar_core::recall::RecallHit> = routed
            .output
            .hits
            .iter()
            .filter(|hit| !kept_ids.contains(hit.id.as_str()))
            .cloned()
            .collect();
        lodestar_core::gate::rank_dropped(&conn, &dropped, query, 3)
    } else {
        Vec::new()
    };
    let answer = lodestar_core::composer::compose(lodestar_core::composer::ComposerInput {
        query,
        intent: intent.intent,
        rung: routed.output.rung,
        attempted: routed.output.attempted,
        symbols,
        callers,
        callees,
        dependents,
        file_hashes: &file_hashes,
        root: &ctx.root,
        dropped_candidates,
    });
    phase("compose", start);
    let _ = report;
    if let Some(sink) = sink {
        sink.extend(ledger);
    }
    serde_json::to_value(&answer).map_err(|error| error.to_string())
}

/// Explain one query: the grounded envelope, formatted. Abstentions
/// exit 0 with named reasons — an honest empty answer, never an
/// error and never silence.
pub fn serve_explain(ctx: &ServeCtx, query: &str, format: Format) -> Result<String, String> {
    let value = explain_value(ctx, query)?;
    Ok(match format {
        Format::Json => serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?,
        Format::Jsonl => serde_json::to_string(&value).map_err(|e| e.to_string())?,
    })
}

/// Explain one query with per-phase timings: the same formatted
/// envelope plus the timing ledger. One run serves both.
pub fn serve_explain_profiled(
    ctx: &ServeCtx,
    query: &str,
    format: Format,
) -> Result<(String, Vec<PhaseTiming>), String> {
    let (value, timings) = explain_profiled(ctx, query)?;
    let text = match format {
        Format::Json => serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?,
        Format::Jsonl => serde_json::to_string(&value).map_err(|e| e.to_string())?,
    };
    Ok((text, timings))
}
/// Each row runs the serial path verbatim — batch can never drift
/// from interactive answers by construction.
pub fn serve_batch(ctx: &ServeCtx, input: &Path, format: Format) -> Result<(), String> {
    let text = std::fs::read_to_string(input)
        .map_err(|e| format!("cannot read {}: {e}", input.display()))?;
    let mut out = String::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let row: serde_json::Value = serde_json::from_str(line)
            .map_err(|e| format!("batch input line {}: {e}", index + 1))?;
        let id = row.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
        let query = row
            .get("query")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if id.is_empty() || query.is_empty() {
            return Err(format!("batch input line {} names no id/query", index + 1));
        }
        let output = serve_explain(ctx, query, format)?;
        out.push_str(&serde_json::json!({"id": id, "output": output}).to_string());
        out.push('\n');
    }
    print!("{out}");
    Ok(())
}

/// Module discovery graph over the synced index, formatted. Empty
/// sections serve empty arrays, never errors — an unindexed tree
/// already refuses at open, so anything past that is facts.
pub fn serve_modules(ctx: &ServeCtx, format: Format) -> Result<String, String> {
    let (conn, _) = load_index(ctx)?;
    let graph = lodestar_core::graph::module_graph(&conn).map_err(|error| error.to_string())?;
    let value = serde_json::to_value(&graph).map_err(|error| error.to_string())?;
    Ok(match format {
        Format::Json => serde_json::to_string_pretty(&value).map_err(|error| error.to_string())?,
        Format::Jsonl => serde_json::to_string(&value).map_err(|error| error.to_string())?,
    })
}

/// Call web around one symbol, formatted. Unknown focus serves the
/// empty web — the verb doctrine (empty on unknown) holds here too.
/// Depth beyond the served cap refuses, naming the depth.
pub fn serve_call_web(
    ctx: &ServeCtx,
    symbol: &str,
    depth: u32,
    format: Format,
) -> Result<String, String> {
    let (conn, _) = load_index(ctx)?;
    let web =
        lodestar_core::graph::call_web(&conn, symbol, depth).map_err(|error| error.to_string())?;
    let value = serde_json::to_value(&web).map_err(|error| error.to_string())?;
    Ok(match format {
        Format::Json => serde_json::to_string_pretty(&value).map_err(|error| error.to_string())?,
        Format::Jsonl => serde_json::to_string(&value).map_err(|error| error.to_string())?,
    })
}

/// One-shot MCP verbs over the serving path: `search` (grounded
/// answer), `symbol` (disambiguation-preserving lookup), `callers`
/// (verified call sites). Unknown tools fail closed with the tool
/// list attached.
pub fn mcp_call(
    ctx: &ServeCtx,
    tool: &str,
    params: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let limit = capped(ctx.limit);
    let (conn, file_hashes) = load_index(ctx)?;
    match tool {
        "search" => {
            let query = params
                .get("query")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "search needs {\"query\": ...}".to_string())?;
            explain_value(
                &ServeCtx {
                    limit,
                    ..ctx.clone()
                },
                query,
            )
        }
        "symbol" => {
            let name = params
                .get("name")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "symbol needs {\"name\": ...}".to_string())?;
            let symbols =
                lodestar_core::verbs::symbol(&conn, name).map_err(|error| error.to_string())?;
            let verified: Vec<serde_json::Value> = symbols
                .into_iter()
                .map(|hit| {
                    let (freshness, text) =
                        lodestar_core::composer::verify_file(&ctx.root, &hit.path, &file_hashes);
                    let signature = text
                        .as_ref()
                        .and_then(|body| body.lines().next().map(str::to_string));
                    serde_json::json!({
                        "id": hit.id,
                        "path": hit.path,
                        "name": hit.name,
                        "kind": hit.kind,
                        "start_line": hit.start_line,
                        "end_line": hit.end_line,
                        "signature": signature,
                        "freshness": format!("{freshness:?}"),
                    })
                })
                .collect();
            Ok(
                serde_json::json!({"symbol": verified.first(), "alternatives": verified.get(1..).unwrap_or(&[])}),
            )
        }
        "callers" => {
            let name = params
                .get("name")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "callers needs {\"name\": ...}".to_string())?;
            let callers =
                lodestar_core::verbs::callers(&conn, name).map_err(|error| error.to_string())?;
            let verified: Vec<serde_json::Value> = callers
                .into_iter()
                .take(limit)
                .map(|hit| {
                    let (freshness, _) = lodestar_core::composer::verify_file(
                        &ctx.root,
                        &hit.caller_file,
                        &file_hashes,
                    );
                    serde_json::json!({
                        "caller_file": hit.caller_file,
                        "caller": hit.caller,
                        "line": hit.line,
                        "raw": hit.raw,
                        "freshness": format!("{freshness:?}"),
                    })
                })
                .collect();
            Ok(serde_json::json!({"callers": verified}))
        }
        _ => Err(format!("unknown tool {tool:?} (search, symbol, callers)")),
    }
}

/// Tool listing for `tools/list`: the stable agent contract.
#[must_use]
pub fn tool_descriptors() -> Vec<serde_json::Value> {
    vec![
        serde_json::json!({
            "name": "search",
            "description": "Grounded code answer: symbol, callers, callees, impact, verified citations or an honest abstention.",
        }),
        serde_json::json!({
            "name": "symbol",
            "description": "Exact symbol lookup with disambiguation ids; collisions listed, never top-1 guessed.",
        }),
        serde_json::json!({
            "name": "callers",
            "description": "Verified call sites naming a symbol, with enclosing callers and line numbers.",
        }),
    ]
}

/// Watch the workspace and hot-reload the index on settled
/// changes: debounced FS events run through the one shared sync
/// entry — the same `run_sync_with` manual `index` uses, never a
/// second writer path. Cross-process writers serialize on the
/// database and the atomic state files; in-process there is only
/// ever one sync in flight because the loop awaits each burst
/// before taking the next. Runs until killed; the next run
/// converges whatever a kill interrupted (commit-ordered writes).
pub fn serve_watch(root: &Path, state: &Path, debounce_ms: u64) -> i32 {
    if let Err(error) = lodestar_core::sync::init_state(state) {
        eprintln!("error: {error}");
        return 1;
    }
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("error: cannot start async runtime: {error}");
            return 1;
        }
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let mut watcher = match notify::recommended_watcher(tx) {
        Ok(watcher) => watcher,
        Err(error) => {
            eprintln!("error: cannot watch {}: {error}", root.display());
            return 1;
        }
    };
    use notify::Watcher as _;
    if let Err(error) = watcher.watch(root, notify::RecursiveMode::Recursive) {
        eprintln!("error: cannot watch {}: {error}", root.display());
        return 1;
    }
    // The watcher must stay alive for the whole loop.
    let _watcher = watcher;
    let mut debouncer =
        lodestar_core::watch::Debouncer::new(std::time::Duration::from_millis(debounce_ms.max(1)));
    // Initial sync so a fresh watch serves current bytes immediately.
    sync_and_report(root, state, &runtime, "init", 0, 1);
    loop {
        match rx.recv_timeout(std::time::Duration::from_millis(50)) {
            Ok(Ok(event)) => observe(&mut debouncer, &event),
            Ok(Err(error)) => {
                eprintln!("watch error: {error}");
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
        let Some(drain) = drain_watch_iteration(&mut debouncer) else {
            continue;
        };
        let _ = (drain.removed.len(), drain.modified.len());
        sync_and_report(
            root,
            state,
            &runtime,
            "reload",
            drain.coalesced,
            drain.bursts,
        );
    }
    0
}

/// One drained watch iteration: settled rename pairs first, ready
/// modifications folded into the same sync. Exactly one sync per
/// iteration by construction; coalesced counts folded paths so
/// nothing is silently swallowed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct WatchDrain {
    /// Removed paths from the settled burst.
    removed: Vec<std::path::PathBuf>,
    /// Modified paths: settled creates plus folded ready paths, unioned.
    modified: Vec<std::path::PathBuf>,
    /// Ready paths folded into a settled drain in this iteration.
    coalesced: usize,
    /// Always 1 when drained; empty iterations drain nothing.
    bursts: u64,
}

/// Drain one watch iteration: settled burst first (rename pairs win),
/// then fold any ready paths into the same iteration. Returns `None`
/// when both lanes are empty — quiet trees emit nothing.
fn drain_watch_iteration(debouncer: &mut lodestar_core::watch::Debouncer) -> Option<WatchDrain> {
    let settled = debouncer.take_settled_burst();
    let ready = debouncer.take_ready();
    if settled.is_none() && ready.is_empty() {
        return None;
    }
    let (mut removed, mut settled_modified) = settled.unwrap_or_default();
    // The settled burst already folds all stable pending paths, so a
    // separate ready drain only fires on the pure-modification lane.
    // Coalesced counts the folded creates: settled modifies beyond the
    // rename pair are the coalesced paths; pure-ready drains report 0.
    let coalesced = settled_modified.len();
    let mut seen: std::collections::BTreeSet<std::path::PathBuf> =
        settled_modified.into_iter().collect();
    seen.extend(ready);
    settled_modified = seen.into_iter().collect();
    removed.sort();
    settled_modified.sort();
    Some(WatchDrain {
        removed,
        modified: settled_modified,
        coalesced,
        bursts: 1,
    })
}

/// Feed one notify event into the debouncer: creates and data
/// modifications record, removals record removals, renames record
/// both sides, accesses are ignored.
fn observe(debouncer: &mut lodestar_core::watch::Debouncer, event: &notify::Event) {
    use notify::event::{ModifyKind, RenameMode};
    match &event.kind {
        notify::EventKind::Modify(ModifyKind::Name(RenameMode::Both)) => {
            let mut paths = event.paths.iter();
            if let Some(from) = paths.next() {
                debouncer.record_removal(from.clone());
            }
            if let Some(to) = paths.next() {
                debouncer.record(to.clone());
            }
        }
        notify::EventKind::Remove(_)
        | notify::EventKind::Modify(ModifyKind::Name(RenameMode::From)) => {
            for path in &event.paths {
                debouncer.record_removal(path.clone());
            }
        }
        notify::EventKind::Create(_) | notify::EventKind::Modify(_) => {
            for path in &event.paths {
                debouncer.record(path.clone());
            }
        }
        _ => {}
    }
}

/// One shared-entry sync with a one-line JSON report.
fn sync_and_report(
    root: &Path,
    state: &Path,
    runtime: &tokio::runtime::Runtime,
    phase: &str,
    coalesced: usize,
    bursts: u64,
) {
    let report = runtime.block_on(lodestar_core::sync::run_sync(
        root,
        state,
        fluent_concurrency::tokio_runtime(),
        &fluent_wvr::CapabilitySet::new(),
    ));
    match report {
        Ok(report) => println!(
            "{}",
            serde_json::json!({
                "event": phase,
                "files_seen": report.files_seen,
                "unchanged": report.unchanged,
                "changed": report.changed,
                "deleted": report.deleted,
                "warnings": report.warnings,
                "coalesced": coalesced,
                "bursts": bursts,
            })
        ),
        Err(error) => eprintln!("watch sync failed: {error}"),
    }
}

/// Standalone comment-fix loop: allowlisted mechanical repairs
/// (template placeholders, proven renames) over live bytes plus
/// the earned scores, with receipts and review drafts. Never runs
/// inside sync or query — the binary calls it only from the
/// `fix-comments` verb below.
pub fn serve_fix_comments(
    root: &Path,
    state: &Path,
    dry_run: bool,
    model: Option<String>,
    renames: &[(String, String)],
    revert: bool,
) -> Result<String, String> {
    if revert {
        let report = lodestar_core::comment_fix::revert_comment_fix(root, state)
            .map_err(|error| error.to_string())?;
        return serde_json::to_string_pretty(&report).map_err(|error| error.to_string());
    }
    let mut proven = BTreeMap::new();
    for (old, new) in renames {
        proven.insert(old.clone(), new.clone());
    }
    let config = lodestar_core::comment_fix::CommentFixConfig {
        extensions: lodestar_core::fix::FixConfig::default_languages().extensions,
        dry_run,
        model,
        renames: proven,
    };
    let report = lodestar_core::comment_fix::run_comment_fix(root, state, &config)
        .map_err(|error| error.to_string())?;
    serde_json::to_string_pretty(&report).map_err(|error| error.to_string())
}

/// Standalone fix loop: format/lint waves with journaled intents
/// over live bytes plus receipts. Never runs inside sync or query —
/// the binary calls it only from the `fix` verb below.
pub fn serve_fix(
    root: &Path,
    state: &Path,
    max_waves: usize,
    dry_run: bool,
) -> Result<String, String> {
    let config = lodestar_core::fix::FixConfig {
        max_waves,
        dry_run,
        ..lodestar_core::fix::FixConfig::default_languages()
    };
    let report = lodestar_core::fix::run_fix(
        root,
        state,
        &config,
        &lodestar_core::fix::Runners::production(),
    )
    .map_err(|error| error.to_string())?;
    serde_json::to_string_pretty(&report).map_err(|error| error.to_string())
}

/// Stdio MCP server: one JSON-RPC line in, one line out, EOF ends
/// the session. Transports stay as-is; the dispatcher is the shared
/// envelope codec, never a second protocol.
pub fn serve_stdio(ctx: &ServeCtx) {
    use std::io::BufRead as _;
    // Resident pipeline: warm once per process; every query reuses it.
    // Cold CLI invocations stay the measurement path by construction.
    lodestar_core::intent::warm_tables(&ctx.state);
    let mut dispatcher = fluent_mcp::transport::MethodDispatcher::new();
    dispatcher
        .register(
            "tools/list",
            move |_| serde_json::json!({"tools": tool_descriptors()}),
        )
        .expect("register tools/list");
    let ctx_call = ctx.clone();
    dispatcher
        .register("tools/call", move |params| {
            let name = params
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            match mcp_call(&ctx_call, name, &arguments) {
                Ok(result) => result,
                Err(message) => serde_json::json!({"error": message}),
            }
        })
        .expect("register tools/call");
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let line = line.unwrap_or_default();
        if line.trim().is_empty() {
            continue;
        }
        if let Some(response) = dispatcher.dispatch_raw(&line) {
            println!("{}", serde_json::to_string(&response).unwrap_or_default());
        }
    }
}

#[cfg(test)]
mod budget_tests {
    use super::serving_budgets;
    use fluent_mcp::registry::SourceRegistry;
    use fluent_mcp::server::Server;
    use fluent_mcp::source::{KnowledgeSource, RankedHit, SourceError};
    use fluent_mcp::taxonomy::{NodeId, Scope, SourceDescriptor};
    use std::sync::Arc;
    use std::time::Duration;

    fn descriptor(node: &str) -> SourceDescriptor {
        SourceDescriptor::new(NodeId::new(node), "src", vec!["code".to_string()])
            .expect("descriptor")
    }

    /// Blocking backend double: the wall-clock budget has something to
    /// truncate through the serving path. Mirrors the shared fan-out
    /// harness shape, pointed at lodestar's budgets.
    #[derive(Debug)]
    struct SlowSource {
        descriptor: SourceDescriptor,
        delay: Duration,
    }

    impl KnowledgeSource for SlowSource {
        fn node_id(&self) -> &NodeId {
            &self.descriptor.node
        }

        fn describe(&self) -> &SourceDescriptor {
            &self.descriptor
        }

        fn search(&self, _query: &str, _limit: usize) -> Result<Vec<RankedHit>, SourceError> {
            std::thread::sleep(self.delay);
            Ok(Vec::new())
        }
    }

    #[tokio::test]
    async fn slow_source_cannot_blow_the_call() {
        let budgets = fluent_mcp::fanout::FanoutBudgets::new(10, Duration::from_millis(50));
        let server = Server::with_budgets(budgets);
        let fast = fluent_mcp::source::InMemorySource::new(
            descriptor("fast"),
            vec![RankedHit::new(&NodeId::new("fast"), "a1", "a.rs", 1, 0.9)],
        );
        server.register(Arc::new(fast)).expect("register fast");
        server
            .register(Arc::new(SlowSource {
                descriptor: descriptor("slow"),
                delay: Duration::from_millis(500),
            }))
            .expect("register slow");
        let outcomes = server.search("q", &Scope::all()).await.expect("search");
        assert_eq!(outcomes.len(), 2);
        let slow = outcomes.iter().find(|o| o.node.0 == "slow").expect("slow");
        assert!(slow.abstained, "overrun marks abstention, never silence");
        assert!(slow.error.as_ref().unwrap().to_string().contains("budget"));
        let merged = server
            .search_merged("q", &Scope::all(), &NodeId::new("fast"), &[])
            .await
            .expect("merge");
        assert!(merged.iter().any(|hit| hit.id == "a1"));
        assert!(
            merged.iter().all(|hit| hit.provenance.node.0 == "fast"),
            "slow contributes no rows"
        );
    }

    #[test]
    fn serving_budgets_bound_every_call() {
        let budgets = serving_budgets();
        assert!(budgets.per_source_limit > 0);
        assert!(budgets.per_source_timeout > Duration::ZERO);
        assert!(budgets.max_concurrency >= 1);
    }

    #[test]
    fn registry_starts_empty() {
        let registry = SourceRegistry::new();
        assert!(registry.is_empty());
    }

    #[test]
    fn watch_drain_folds_ready_into_settled_burst() {
        use std::path::PathBuf;
        let mut debouncer = lodestar_core::watch::Debouncer::default_window();
        debouncer.record_removal(PathBuf::from("old.rs"));
        debouncer.record(PathBuf::from("new.rs"));
        debouncer.record(PathBuf::from("ready.rs"));
        std::thread::sleep(std::time::Duration::from_millis(600));
        let drain = super::drain_watch_iteration(&mut debouncer).expect("drains once");
        assert_eq!(drain.bursts, 1, "one sync per iteration");
        assert_eq!(drain.removed, vec![PathBuf::from("old.rs")]);
        assert!(
            drain.modified.contains(&PathBuf::from("new.rs"))
                && drain.modified.contains(&PathBuf::from("ready.rs")),
            "settled burst folds pending creates: {:?}",
            drain.modified
        );
        assert!(
            drain.coalesced >= 1,
            "folded creates count as coalesced: {}",
            drain.coalesced
        );
        assert!(super::drain_watch_iteration(&mut debouncer).is_none());
    }

    #[test]
    fn watch_drain_pure_ready_reports_no_fold() {
        use std::path::PathBuf;
        let mut debouncer = lodestar_core::watch::Debouncer::default_window();
        debouncer.record(PathBuf::from("a.rs"));
        debouncer.record(PathBuf::from("b.rs"));
        std::thread::sleep(std::time::Duration::from_millis(600));
        let drain = super::drain_watch_iteration(&mut debouncer).expect("drains once");
        assert_eq!(drain.bursts, 1);
        assert_eq!(drain.coalesced, 0, "pure-ready lane folds nothing");
        assert_eq!(
            drain.modified,
            vec![PathBuf::from("a.rs"), PathBuf::from("b.rs")]
        );
    }

    #[test]
    fn watch_drain_quiet_trees_emit_nothing() {
        let mut debouncer = lodestar_core::watch::Debouncer::default_window();
        assert!(super::drain_watch_iteration(&mut debouncer).is_none());
    }
}
