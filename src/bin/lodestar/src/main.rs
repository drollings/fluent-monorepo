#![forbid(unsafe_code)]

//! `lodestar` command-line interface.
//!
//! Early surface: help/version, a default dispatch, the harness search
//! contract, and the scorecard ratchet. Real retrieval lands later.

mod openai;
mod score;
mod scorecard_cmd;
mod serve;

use clap::{Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

/// Output shape for serving verbs: one JSON document, or one JSON
/// object per line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
enum FormatArg {
    /// Pretty-printed JSON document.
    #[default]
    Json,
    /// Single-line JSON object.
    Jsonl,
}

impl From<FormatArg> for serve::Format {
    fn from(format: FormatArg) -> Self {
        match format {
            FormatArg::Json => Self::Json,
            FormatArg::Jsonl => Self::Jsonl,
        }
    }
}

/// Ablation switchboard for the bench harness: which recall rungs
/// run, whether the gate filters, how the phrase rung tokenizes.
/// Hidden from `--help`: humans never need it, the bench drives it.
/// Stdout schema is byte-identical to the unablated path; only the
/// retrieved set may differ. No serving semantic may read this.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
enum Ablate {
    /// Shipped ladder, strict gate, lemma expansion.
    #[default]
    Full,
    /// Precise rung only, strict gate.
    Precise,
    /// Phrase rung only, strict gate.
    Phrase,
    /// Full ladder, keep-all gate (no filtering).
    NoGate,
    /// Full ladder, phrase rung on surface forms only.
    NoLemma,
    /// Every rung runs and fuses; no suppression.
    NoFusion,
}

impl Ablate {
    /// Recall config plus whether the strict gate stays on.
    /// No-gate is the only variant that touches the gate; the rest
    /// vary recall alone so each ablation names one mechanism.
    fn plan(self) -> (lodestar_core::recall::RecallConfig, bool) {
        use lodestar_core::recall::RecallConfig;
        match self {
            Ablate::Full => (RecallConfig::Full, true),
            Ablate::Precise => (RecallConfig::PreciseOnly, true),
            Ablate::Phrase => (RecallConfig::PhraseOnly, true),
            Ablate::NoGate => (RecallConfig::Full, false),
            Ablate::NoLemma => (RecallConfig::LemmaOff, true),
            Ablate::NoFusion => (RecallConfig::FuseAll, true),
        }
    }
}

/// Monorepo-native best-of-breed code intelligence.
///
/// Deploy knobs resolve CLI flag, then environment
/// (`LODESTAR_ROOT`, `LODESTAR_STATE_DIR`, `LODESTAR_LIMIT`), then
/// built-in default. Machine output goes to stdout; diagnostics
/// and errors go to stderr; processes hold no state between runs.
#[derive(Parser)]
#[command(
    name = "lodestar",
    version,
    about = "Monorepo-native best-of-breed code intelligence"
)]
/// Monorepo-native best-of-breed code intelligence.
///
/// Deploy knobs resolve CLI flag, then environment
/// (`LODESTAR_ROOT`, `LODESTAR_STATE_DIR`, `LODESTAR_LIMIT`), then
/// built-in default. Machine output goes to stdout; diagnostics
/// and errors go to stderr; processes hold no state between runs.
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Run one query; print the compact JSON envelope.
    /// Empty until retrieval lands (exit 0 either way).
    Search {
        /// Verbatim query text.
        query: String,
        /// Workspace root (accepted now, opened later).
        #[arg(short = 'w', long = "workspace")]
        workspace: Option<PathBuf>,
        /// Index database path (accepted now, opened later).
        #[arg(short = 'o', long = "db")]
        db: Option<PathBuf>,
        /// Ranked-row cap.
        #[arg(short = 'l', long = "limit")]
        limit: Option<usize>,
        /// Compact machine output.
        #[arg(long)]
        compact: bool,
        /// Measurement ablation for the bench harness (hidden:
        /// human output schema is unchanged).
        #[arg(long, hide = true, value_enum, default_value_t = Ablate::Full)]
        ablate: Ablate,
    },
    /// Run id/query rows; one `{"id","output"}` JSONL line per id.
    SearchBatch {
        /// Batch input: JSONL with `{"id","query"}` per line.
        #[arg(long)]
        input: PathBuf,
        /// Workspace root (accepted now, opened later).
        #[arg(short = 'w', long = "workspace")]
        workspace: Option<PathBuf>,
        /// Index database path (accepted now, opened later).
        #[arg(short = 'o', long = "db")]
        db: Option<PathBuf>,
        /// Ranked-row cap.
        #[arg(short = 'l', long = "limit")]
        limit: Option<usize>,
        /// Compact machine output.
        #[arg(long)]
        compact: bool,
        /// Measurement ablation for the bench harness (hidden:
        /// human output schema is unchanged).
        #[arg(long, hide = true, value_enum, default_value_t = Ablate::Full)]
        ablate: Ablate,
    },
    /// Create the sync state dir and generation marker (idempotent).
    Init {
        /// State dir to create (`generation.json` lives here).
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
    /// Sync the workspace into the state dir (gated ingest + index).
    Index {
        /// Workspace root to walk.
        #[arg(long)]
        root: Option<PathBuf>,
        /// State dir to write.
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
    /// Answer one question with verified citations or an honest
    /// abstention (recall → gate → composer over the synced index).
    Explain {
        /// Asked question.
        #[arg(long)]
        query: String,
        /// Workspace root the index mirrors.
        #[arg(long)]
        root: Option<PathBuf>,
        /// Synced state dir.
        #[arg(long)]
        state_dir: Option<PathBuf>,
        /// Row cap (bounded by serving budgets).
        #[arg(short = 'l', long)]
        limit: Option<usize>,
        /// Output shape.
        #[arg(long, default_value_t = FormatArg::Json, value_enum)]
        format: FormatArg,
        /// Emit per-phase wall timings as JSON on stderr (stdout
        /// stays byte-identical to the unprofiled answer).
        #[arg(long)]
        profile: bool,
    },
    /// Batch explain: `{"id","query"}` JSONL in, `{"id","output"}`
    /// JSONL out, each row running the serial path verbatim.
    ExplainBatch {
        /// Batch input: JSONL with `{"id","query"}` per line.
        #[arg(long)]
        input: PathBuf,
        /// Workspace root the index mirrors.
        #[arg(long)]
        root: Option<PathBuf>,
        /// Synced state dir.
        #[arg(long)]
        state_dir: Option<PathBuf>,
        /// Row cap (bounded by serving budgets).
        #[arg(short = 'l', long)]
        limit: Option<usize>,
        /// Output shape per row.
        #[arg(long, default_value_t = FormatArg::Jsonl, value_enum)]
        format: FormatArg,
    },
    /// Serve the MCP tool surface over stdio JSON-RPC (one line in,
    /// one line out; EOF ends the session).
    Serve {
        /// Workspace root the index mirrors.
        #[arg(long)]
        root: Option<PathBuf>,
        /// Synced state dir.
        #[arg(long)]
        state_dir: Option<PathBuf>,
        /// Row cap (bounded by serving budgets).
        #[arg(short = 'l', long)]
        limit: Option<usize>,
    },
    /// Watch the workspace and hot-reload the index on settled
    /// changes, debounced. Same single-writer sync entry as manual
    /// index — no second writer path.
    Watch {
        /// Workspace root to watch (recursive).
        #[arg(long)]
        root: Option<PathBuf>,
        /// Synced state dir.
        #[arg(long)]
        state_dir: Option<PathBuf>,
        /// Quiet window in milliseconds before a burst syncs.
        #[arg(long, default_value_t = 500)]
        debounce_ms: u64,
    },
    /// Repair workspace files in place: format/lint waves with
    /// journaled intents, rename adoption, and stuck flags. Reads
    /// live bytes plus receipts; never runs inside sync or query.
    Fix {
        /// Workspace root to repair.
        #[arg(long)]
        root: Option<PathBuf>,
        /// Synced state dir (journal, intents, stuck flags).
        #[arg(long)]
        state_dir: Option<PathBuf>,
        /// Wave budget (waves stop at fixpoint or this cap).
        #[arg(long, default_value_t = 3)]
        max_waves: usize,
        /// Report-only: compute verdicts, write nothing.
        #[arg(long)]
        check: bool,
    },
    /// Repair comment docs in place: allowlisted mechanical classes
    /// only (template placeholders, proven renames) with receipts;
    /// human prose yields review drafts, never edits. Reads live
    /// bytes plus the earned scores; never runs inside sync or query.
    FixComments {
        /// Workspace root to repair.
        #[arg(long)]
        root: Option<PathBuf>,
        /// Synced state dir (scores, journal, drafts).
        #[arg(long)]
        state_dir: Option<PathBuf>,
        /// Report-only: compute verdicts, write nothing.
        #[arg(long)]
        check: bool,
        /// Honor stored rows only from this model.
        #[arg(long)]
        model: Option<String>,
        /// Proven rename mapping (`OLD=NEW`, repeatable).
        #[arg(long, value_parser = parse_rename)]
        rename: Vec<(String, String)>,
        /// Restore pre-images from the journal instead of repairing.
        #[arg(long)]
        revert: bool,
    },
    /// Score documented symbols: deterministic plus model verdicts,
    /// persisted hash-keyed with provenance tiers. Explicit
    /// offline command only — never runs inside sync or query.
    Score {
        /// Synced state dir (reads the index, writes scores.db).
        #[arg(long)]
        state_dir: Option<PathBuf>,
        /// Workspace root for drift-suspect code excerpts (optional;
        /// without it every suspect keeps the v1 prompt).
        #[arg(long)]
        root: Option<PathBuf>,
        /// Model id for drift-suspect judgments (flag wins, else
        /// LODESTAR_OPENAI_SUSPECT_MODEL, else `decision`).
        #[arg(long)]
        suspect_model: Option<String>,
        /// Model id (flag wins, else LODESTAR_OPENAI_MODEL).
        #[arg(long)]
        model: Option<String>,
        /// OpenAI-compatible base URL (flag wins, else
        /// LODESTAR_OPENAI_BASE_URL). API key comes from
        /// LODESTAR_OPENAI_API_KEY only — never a flag.
        #[arg(long)]
        base_url: Option<String>,
    },
    /// Module discovery graph: files plus resolved import edges as
    /// versioned JSON (the machine contract for graph consumers).
    Modules {
        /// Workspace root the index mirrors.
        #[arg(long)]
        root: Option<PathBuf>,
        /// Synced state dir.
        #[arg(long)]
        state_dir: Option<PathBuf>,
        /// Output shape.
        #[arg(long, default_value_t = FormatArg::Json, value_enum)]
        format: FormatArg,
    },
    /// Call web around one symbol: definitions plus caller/callee
    /// edges N hops both directions, as versioned JSON.
    CallWeb {
        /// Focus symbol name.
        #[arg(long)]
        symbol: String,
        /// Expansion hops (both directions, capped).
        #[arg(long, default_value_t = 2)]
        depth: u32,
        /// Workspace root the index mirrors.
        #[arg(long)]
        root: Option<PathBuf>,
        /// Synced state dir.
        #[arg(long)]
        state_dir: Option<PathBuf>,
        /// Output shape.
        #[arg(long, default_value_t = FormatArg::Json, value_enum)]
        format: FormatArg,
    },
    /// One-shot MCP verb: run one tool call and print its result.
    Mcp {
        /// Tool name (`search`, `symbol`, `callers`).
        tool: String,
        /// Tool params as a JSON object.
        #[arg(long)]
        params: String,
        /// Workspace root the index mirrors.
        #[arg(long)]
        root: Option<PathBuf>,
        /// Synced state dir.
        #[arg(long)]
        state_dir: Option<PathBuf>,
        /// Row cap (bounded by serving budgets).
        #[arg(short = 'l', long)]
        limit: Option<usize>,
        /// Output shape.
        #[arg(long, default_value_t = FormatArg::Json, value_enum)]
        format: FormatArg,
    },
    /// Ratchet the frozen battery, hygiene, and latency against the
    /// checked-in baseline. Exit 0 clean, 2 on any ratchet violation.
    Scorecard {
        /// Run result JSON (`bench run-live --out` artifact).
        #[arg(long)]
        run: Option<PathBuf>,
        /// Paraphrase report JSON (absent = unmeasurable, never a fail).
        #[arg(long)]
        paraphrase_report: Option<PathBuf>,
        /// Checked-in baseline file.
        #[arg(long, default_value = "bench/lodestar-scorecard-baseline.json")]
        baseline: PathBuf,
        /// Goldens JSONL for the hygiene lint.
        #[arg(long, default_value = "bench/goldens/lodestar-dev.jsonl")]
        goldens: PathBuf,
        /// Tree root the hygiene lint scans.
        #[arg(long, default_value = ".")]
        hygiene_root: PathBuf,
        /// Rewrite the baseline instead of scoring.
        #[arg(long)]
        update_baseline: bool,
        /// Rewrite the absolute bounds instead of scoring.
        #[arg(long)]
        update_bounds: bool,
        /// Mandatory reason for a baseline rewrite.
        #[arg(long)]
        reason: Option<String>,
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
    },
}

/// Empty compact envelope: the harness parses the first JSON value,
/// so this shape stays stable. Missing or unreadable index serves
/// the same empty envelope the stub always served (contract-pinned
/// by the search tests) — the harness reads it as abstain.
fn empty_envelope() -> String {
    "{\"stages\":[]}".to_string()
}

/// One serial search rendering: recall ladder plus the Search gate
/// over the index at `db`, stages carrying ranked source paths.
/// Anything unusable in the chain falls back to the empty envelope.
/// The ablation switch only restricts which rungs run and whether
/// the gate filters; the envelope schema never changes.
fn render_search(
    query: &str,
    limit: usize,
    db: Option<&std::path::Path>,
    ablate: Ablate,
) -> String {
    match db {
        Some(path) => search_index(query, limit, path, ablate).unwrap_or_else(|_| empty_envelope()),
        None => empty_envelope(),
    }
}

/// Ranked source paths for one query: intent-routed verbs or the
/// precise → phrase → vector ladder, strict-gated for the search
/// surface. Ablated runs vary the ladder config and/or the gate
/// policy, and nothing else — same index, same fusion, same
/// envelope; steered queries bypass rungs in every config.
fn search_index(
    query: &str,
    limit: usize,
    db: &std::path::Path,
    ablate: Ablate,
) -> Result<String, String> {
    if let Some(state) = db.parent() {
        lodestar_core::intent::warm_tables(state);
    }
    let conn = lodestar_core::index::open_readonly(db).map_err(|error| error.to_string())?;
    let staged = lodestar_core::vectors::Memtable::default();
    let (config, strict) = ablate.plan();
    let terms = common_core::string::fts_match_tokens(query);
    let gate = if strict {
        lodestar_core::gate::policy_for_surface(terms.len(), lodestar_core::gate::Surface::Search)
    } else {
        lodestar_core::gate::RecallGate::default()
    };
    let gated =
        lodestar_core::route::route_gated(&conn, &staged, query, None, limit, config, &gate)
            .map_err(|error| error.to_string())?;
    let kept = gated.kept;
    let mut statement = conn
        .prepare("SELECT file_path FROM fragments WHERE id = ?1")
        .map_err(|error| error.to_string())?;
    let mut stages = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for hit in &kept {
        let path: String = statement
            .query_row([hit.id.as_str()], |row| row.get(0))
            .map_err(|error| error.to_string())?;
        if seen.insert(path.clone()) {
            stages.push(serde_json::json!({"source": path}));
        }
    }
    Ok(serde_json::json!({"stages": stages}).to_string())
}

/// Batch row: id plus the exact stdout serial search would print.
fn render_batch_line(id: &str, output: &str) -> String {
    serde_json::json!({"id": id, "output": output}).to_string()
}

fn cmd_search_batch(
    input: &std::path::Path,
    db: Option<&std::path::Path>,
    limit: usize,
    ablate: Ablate,
) -> Result<(), String> {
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
        out.push_str(&render_batch_line(
            id,
            &render_search(query, limit, db, ablate),
        ));
        out.push('\n');
    }
    print!("{out}");
    Ok(())
}

fn serve_ctx(root: PathBuf, state_dir: PathBuf, limit: usize) -> serve::ServeCtx {
    lodestar_core::intent::warm_tables(&state_dir);
    serve::ServeCtx {
        root,
        state: state_dir,
        limit,
    }
}

/// Deploy-knob precedence: CLI flag, then environment, then the
/// built-in default. Only root, state dir, and row cap resolve this
/// way — invocation knobs (formats, depths, budgets) stay flags.
fn resolve_root(flag: Option<PathBuf>) -> PathBuf {
    flag.or_else(|| std::env::var_os("LODESTAR_ROOT").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// State dir has no safe default: flag, environment, or a usage
/// error on stderr with the conventional exit code.
fn resolve_state_dir(flag: Option<PathBuf>) -> PathBuf {
    if let Some(dir) = flag.or_else(|| std::env::var_os("LODESTAR_STATE_DIR").map(PathBuf::from)) {
        return dir;
    }
    eprintln!("error: state dir required: pass --state-dir or set LODESTAR_STATE_DIR");
    std::process::exit(2);
}

/// Proven rename mapping for comment repairs: `OLD=NEW`, both
/// sides non-empty. Malformed mappings are usage errors, never guesses.
fn parse_rename(text: &str) -> Result<(String, String), String> {
    match text.split_once('=') {
        Some((old, new)) if !old.is_empty() && !new.is_empty() => {
            Ok((old.to_string(), new.to_string()))
        }
        _ => Err(format!("bad --rename {text:?} (want OLD=NEW)")),
    }
}

/// Row cap: flag, numeric environment, or the built-in ten. A
/// non-numeric environment is a usage error, never a silent ten.
fn resolve_limit(flag: Option<usize>) -> usize {
    match flag {
        Some(limit) => limit,
        None => match std::env::var("LODESTAR_LIMIT") {
            Err(_) => 10,
            Ok(raw) => raw.parse().unwrap_or_else(|_| {
                eprintln!("error: LODESTAR_LIMIT must be a number, got {raw:?}");
                std::process::exit(2);
            }),
        },
    }
}

fn run_init(state_dir: &std::path::Path) -> i32 {
    match lodestar_core::sync::init_state(state_dir) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("error: {error}");
            1
        }
    }
}

fn run_index(root: &std::path::Path, state_dir: &std::path::Path) -> i32 {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    let Ok(runtime) = runtime else {
        eprintln!("error: cannot start async runtime");
        return 1;
    };
    let report = runtime.block_on(lodestar_core::sync::run_sync(
        root,
        state_dir,
        fluent_concurrency::tokio_runtime(),
        &fluent_wvr::CapabilitySet::new(),
    ));
    match report {
        Ok(report) => {
            println!(
                "{}",
                serde_json::json!({
                    "files_seen": report.files_seen,
                    "unchanged": report.unchanged,
                    "changed": report.changed,
                    "deleted": report.deleted,
                    "warnings": report.warnings,
                })
            );
            0
        }
        Err(error) => {
            eprintln!("error: {error}");
            1
        }
    }
}

fn main() {
    common_core::http::ensure_tls_provider();
    let cli = Cli::parse();
    match cli.command {
        None => println!("{}", lodestar_core::DESCRIPTION),
        Some(Commands::Search {
            query,
            limit,
            db,
            ablate,
            ..
        }) => {
            print!(
                "{}",
                render_search(&query, resolve_limit(limit), db.as_deref(), ablate)
            );
        }
        Some(Commands::SearchBatch {
            input,
            limit,
            db,
            ablate,
            ..
        }) => {
            if let Err(message) =
                cmd_search_batch(&input, db.as_deref(), resolve_limit(limit), ablate)
            {
                eprintln!("error: {message}");
                std::process::exit(1);
            }
        }
        Some(Commands::Init { state_dir }) => {
            std::process::exit(run_init(&resolve_state_dir(state_dir)));
        }
        Some(Commands::Index { root, state_dir }) => {
            std::process::exit(run_index(
                &resolve_root(root),
                &resolve_state_dir(state_dir),
            ));
        }
        Some(Commands::Explain {
            query,
            root,
            state_dir,
            limit,
            format,
            profile,
        }) => {
            let ctx = serve_ctx(
                resolve_root(root),
                resolve_state_dir(state_dir),
                resolve_limit(limit),
            );
            if profile {
                match serve::serve_explain_profiled(&ctx, &query, format.into()) {
                    Ok((text, timings)) => {
                        println!("{text}");
                        eprintln!("{}", serde_json::to_string(&timings).unwrap_or_default());
                    }
                    Err(message) => {
                        eprintln!("error: {message}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            match serve::serve_explain(&ctx, &query, format.into()) {
                Ok(text) => println!("{text}"),
                Err(message) => {
                    eprintln!("error: {message}");
                    std::process::exit(1);
                }
            }
        }
        Some(Commands::ExplainBatch {
            input,
            root,
            state_dir,
            limit,
            format,
        }) => {
            let ctx = serve_ctx(
                resolve_root(root),
                resolve_state_dir(state_dir),
                resolve_limit(limit),
            );
            if let Err(message) = serve::serve_batch(&ctx, &input, format.into()) {
                eprintln!("error: {message}");
                std::process::exit(1);
            }
        }
        Some(Commands::Serve {
            root,
            state_dir,
            limit,
        }) => {
            serve::serve_stdio(&serve_ctx(
                resolve_root(root),
                resolve_state_dir(state_dir),
                resolve_limit(limit),
            ));
        }
        Some(Commands::Watch {
            root,
            state_dir,
            debounce_ms,
        }) => {
            let code = serve::serve_watch(
                &resolve_root(root),
                &resolve_state_dir(state_dir),
                debounce_ms,
            );
            std::process::exit(code);
        }
        Some(Commands::Fix {
            root,
            state_dir,
            max_waves,
            check,
        }) => match serve::serve_fix(
            &resolve_root(root),
            &resolve_state_dir(state_dir),
            max_waves,
            check,
        ) {
            Ok(text) => println!("{text}"),
            Err(message) => {
                eprintln!("error: {message}");
                std::process::exit(1);
            }
        },
        Some(Commands::Modules {
            root,
            state_dir,
            format,
        }) => {
            let ctx = serve_ctx(resolve_root(root), resolve_state_dir(state_dir), 10);
            match serve::serve_modules(&ctx, format.into()) {
                Ok(text) => println!("{text}"),
                Err(message) => {
                    eprintln!("error: {message}");
                    std::process::exit(1);
                }
            }
        }
        Some(Commands::CallWeb {
            symbol,
            depth,
            root,
            state_dir,
            format,
        }) => {
            let ctx = serve_ctx(resolve_root(root), resolve_state_dir(state_dir), 10);
            match serve::serve_call_web(&ctx, &symbol, depth, format.into()) {
                Ok(text) => println!("{text}"),
                Err(message) => {
                    eprintln!("error: {message}");
                    std::process::exit(1);
                }
            }
        }
        Some(Commands::Mcp {
            tool,
            params,
            root,
            state_dir,
            limit,
            format,
        }) => {
            let ctx = serve_ctx(
                resolve_root(root),
                resolve_state_dir(state_dir),
                resolve_limit(limit),
            );
            let params: serde_json::Value = match serde_json::from_str(&params) {
                Ok(params) => params,
                Err(error) => {
                    eprintln!("error: bad --params JSON: {error}");
                    std::process::exit(1);
                }
            };
            match serve::mcp_call(&ctx, &tool, &params) {
                Ok(value) => match format.into() {
                    serve::Format::Json => println!(
                        "{}",
                        serde_json::to_string_pretty(&value).unwrap_or_default()
                    ),
                    serve::Format::Jsonl => {
                        println!("{}", serde_json::to_string(&value).unwrap_or_default());
                    }
                },
                Err(message) => {
                    eprintln!("error: {message}");
                    std::process::exit(1);
                }
            }
        }
        Some(Commands::Scorecard {
            run,
            paraphrase_report,
            baseline,
            goldens,
            hygiene_root,
            update_baseline,
            update_bounds,
            reason,
            json,
        }) => {
            let code = scorecard_cmd::cmd_scorecard(&scorecard_cmd::ScorecardOptions {
                run,
                paraphrase_report,
                baseline,
                goldens,
                hygiene_root,
                update_baseline,
                update_bounds,
                reason,
                json,
            });
            std::process::exit(code);
        }
        Some(Commands::FixComments {
            root,
            state_dir,
            check,
            model,
            rename,
            revert,
        }) => {
            if check && revert {
                eprintln!("error: --check and --revert exclude each other");
                std::process::exit(2);
            }
            match serve::serve_fix_comments(
                &resolve_root(root),
                &resolve_state_dir(state_dir),
                check,
                model,
                &rename,
                revert,
            ) {
                Ok(text) => println!("{text}"),
                Err(message) => {
                    eprintln!("error: {message}");
                    std::process::exit(1);
                }
            }
        }
        Some(Commands::Score {
            state_dir,
            root,
            model,
            suspect_model,
            base_url,
        }) => {
            let api_key = std::env::var("LODESTAR_OPENAI_API_KEY").unwrap_or_default();
            match score::resolve_score_endpoints(
                state_dir,
                root.as_deref(),
                model,
                suspect_model,
                base_url,
            ) {
                Err(message) => {
                    eprintln!("{message}");
                    std::process::exit(2);
                }
                Ok(endpoints) => match score::serve_score(&endpoints, root.as_deref(), &api_key) {
                    Ok(text) => println!("{text}"),
                    Err(message) => {
                        eprintln!("error: {message}");
                        std::process::exit(1);
                    }
                },
            }
        }
    }
}
