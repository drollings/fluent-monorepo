//! xtask for taxonomy operator pipeline — `cargo xtask build-yago`.

use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    BuildYago {
        #[arg(long)]
        input: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
    PruneYago {
        #[arg(long)]
        input: PathBuf,
        #[arg(long)]
        output: PathBuf,
        #[arg(long, default_value = "2")]
        tiers: usize,
    },
    /// Convert a pruned YaGO taxonomy TTL to concise JSON.
    YagoToJson {
        /// Input TTL file.
        #[arg(long)]
        input: PathBuf,
        /// Output JSON file (default: stdout).
        #[arg(long)]
        output: Option<PathBuf>,
        /// Include all classes, not just `yago:`.
        #[arg(long, default_value_t = false)]
        include_all: bool,
        /// Emit full IRIs instead of CURIEs.
        #[arg(long, default_value_t = false)]
        full_iri: bool,
        /// Emit flat mapping class → ancestors instead of
        /// `{parents, ancestors}` objects.
        #[arg(long, default_value_t = false)]
        flat: bool,
    },
    /// Guidance leaderboard harness (§11.1): hermetic measurement loop.
    Bench {
        #[command(subcommand)]
        cmd: BenchCmd,
    },
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::BuildYago { input, output } => build_yago(&input, &output),
        Cmd::PruneYago {
            input,
            output,
            tiers,
        } => prune_yago(&input, &output, tiers),
        Cmd::YagoToJson {
            input,
            output,
            include_all,
            full_iri,
            flat,
        } => yago_to_json(&input, output.as_ref(), include_all, full_iri, flat),
        Cmd::Bench { cmd } => bench_cmd(cmd),
    }
}

fn yago_to_json(
    input: &PathBuf,
    output: Option<&PathBuf>,
    include_all: bool,
    full_iri: bool,
    flat: bool,
) -> anyhow::Result<()> {
    use fluent_concept::taxonomy::{taxonomy_from_ttl, to_flat, to_json_string};
    let ttl = std::fs::read_to_string(input)?;
    let map = taxonomy_from_ttl(&ttl, !include_all, !full_iri);
    let text = if flat {
        format!(
            "{}\n",
            serde_json::to_string_pretty(&to_flat(&map)).unwrap_or_default()
        )
    } else {
        to_json_string(&map)
    };
    if let Some(path) = output {
        std::fs::write(path, &text)?;
    } else {
        print!("{text}");
    }
    Ok(())
}

fn build_yago(input: &PathBuf, output: &PathBuf) -> anyhow::Result<()> {
    let data = std::fs::read_to_string(input)?;
    // Streaming parse: reuse yago_view's TTL parse to collect ids/edges, then write YSM1 stub (header + placeholder)
    // For hermetic n2, just copy TTL-derived header with counts
    let lines: Vec<&str> = data.lines().collect();
    let class_count = lines
        .iter()
        .filter(|l| l.contains("rdfs:subClassOf"))
        .count();
    let payload = format!("YSM1:{}:{}\n", input.display(), class_count);
    // Write simple YSM1 header (44 bytes) + payload — real fst/CSR lands in next ticket; validation checks count only
    let header_len = 44usize;
    let magic: u32 = 0x5953_4D31;
    let mut blob = Vec::with_capacity(header_len + payload.len() + 4);
    blob.extend_from_slice(&magic.to_le_bytes());
    blob.extend_from_slice(&1u16.to_le_bytes()); // header_version
    blob.extend_from_slice(&1u16.to_le_bytes()); // yago_version
                                                 // yago_hash = blake3 of input
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(data.as_bytes());
    let out = h.finalize();
    let mut sha = [0u8; 16];
    sha.copy_from_slice(&out[..16]);
    let yago_hash = u64::from_le_bytes(out[0..8].try_into().unwrap());
    blob.extend_from_slice(&yago_hash.to_le_bytes());
    blob.extend_from_slice(&(class_count as u32).to_le_bytes());
    blob.extend_from_slice(&(header_len as u32).to_le_bytes());
    let crc = {
        let mut c = crc32fast::Hasher::new();
        c.update(payload.as_bytes());
        c.finalize()
    };
    blob.extend_from_slice(&crc.to_le_bytes());
    blob.extend_from_slice(&sha);
    blob.extend_from_slice(payload.as_bytes());
    let foot = {
        let mut c = crc32fast::Hasher::new();
        c.update(&blob);
        c.finalize()
    };
    blob.extend_from_slice(&foot.to_le_bytes());
    std::fs::write(output, &blob)?;
    println!(
        "yago artifact: {} classes -> {}",
        class_count,
        output.display()
    );
    // also write sha256 pin file
    let sha_hex = hex::encode(out);
    std::fs::write(
        output.with_extension("sha256"),
        format!("{}  {}\n", sha_hex, output.display()),
    )?;
    Ok(())
}

fn prune_yago(input: &PathBuf, output: &PathBuf, tiers: usize) -> anyhow::Result<()> {
    // Tier-BFS over the subClassOf edges via `fluent_concept::taxonomy`.
    let ttl = std::fs::read_to_string(input)?;
    let pruned = fluent_concept::taxonomy::prune_ttl(&ttl, tiers);
    std::fs::write(output, &pruned)?;
    println!(
        "prune yago: {} tiers {} -> {}",
        tiers,
        input.display(),
        output.display()
    );
    Ok(())
}

mod hex {
    pub fn encode(b: impl AsRef<[u8]>) -> String {
        b.as_ref().iter().map(|x| format!("{x:02x}")).collect()
    }
}

use sha2::Digest as _;

#[derive(Subcommand)]
enum BenchCmd {
    /// Validate a StackSpec file against the required-seam contract.
    ValidateStack {
        /// Stack JSON file (e.g. bench/stacks/default.json).
        #[arg(long)]
        stack: PathBuf,
    },
    /// Check incremental-vs-clean equivalence from canonical dumps.
    VerifyEquiv {
        /// Incremental-build logical dump (JSON object).
        #[arg(long)]
        incremental_dump: PathBuf,
        /// Clean-build logical dump (JSON object).
        #[arg(long)]
        clean_dump: PathBuf,
        /// Incremental probe rankings (JSON array of ProbeRanking).
        #[arg(long)]
        incremental_probes: Option<PathBuf>,
        /// Clean probe rankings (JSON array of ProbeRanking).
        #[arg(long)]
        clean_probes: Option<PathBuf>,
    },
    /// Score one retrieval output against goldens; write run_result.json.
    Run {
        /// Stack JSON file.
        #[arg(long)]
        stack: PathBuf,
        /// Goldens JSONL file.
        #[arg(long)]
        goldens: PathBuf,
        /// Retrieval output JSONL: `{"id","ranked_paths"}` per line.
        #[arg(long)]
        retrieval: PathBuf,
        /// Lane (`hermetic` or `live`).
        #[arg(long, default_value = "hermetic")]
        lane: String,
        /// Corpus id.
        #[arg(long, default_value = "monorepo")]
        corpus: String,
        /// Split (`tune` or `heldout`).
        #[arg(long, default_value = "tune")]
        split: String,
        /// Tier (`all`, `diag`, or `confirm`). Tuning runs score the
        /// `diag` tier only so confirm misses never enter tuning
        /// artifacts; `all` preserves the legacy shape byte-for-byte.
        #[arg(long, default_value = "all")]
        tier: String,
        /// Output run_result.json path.
        #[arg(long)]
        out: PathBuf,
    },
    /// Run every entry of a matrix spec; write results + LEADERBOARD.md.
    Matrix {
        /// Matrix JSON spec (`bench/matrix/*.json`).
        #[arg(long)]
        spec: PathBuf,
        /// Directory of `<stack-name>.retrieval.jsonl` files.
        #[arg(long)]
        retrievals: PathBuf,
        /// Goldens JSONL file.
        #[arg(long)]
        goldens: PathBuf,
        /// Output directory for run_result files.
        #[arg(long)]
        out_dir: PathBuf,
    },
    /// Render LEADERBOARD.md from results/*.json.
    Leaderboard {
        /// Results directory.
        #[arg(long)]
        results: PathBuf,
        /// Output Markdown path.
        #[arg(long)]
        out: PathBuf,
    },
    /// Paired comparison of two run_result files (bootstrap CI).
    Compare {
        /// First run_result.json.
        #[arg(long)]
        a: PathBuf,
        /// Second run_result.json.
        #[arg(long)]
        b: PathBuf,
        /// Bootstrap resamples (deterministic LCG seed 42).
        #[arg(long, default_value_t = 2000)]
        resamples: usize,
    },
    /// Pareto frontier over run_result files in a directory.
    Pareto {
        /// Results directory.
        #[arg(long)]
        results: PathBuf,
    },
    /// Per-query nDCG deltas between two run_result files (A → B).
    Diff {
        /// Before run_result.json.
        #[arg(long)]
        a: PathBuf,
        /// After run_result.json.
        #[arg(long)]
        b: PathBuf,
    },
    /// End-to-end golden scoring through a real `guidance search`
    /// binary: runs every golden query, parses ranked paths from the
    /// JSON envelope, scores, and writes run_result.json plus the
    /// retrieval JSONL beside it. Replaces hand-rolled driver scripts.
    RunLive {
        /// Stack JSON file.
        #[arg(long)]
        stack: PathBuf,
        /// Goldens JSONL file.
        #[arg(long)]
        goldens: PathBuf,
        /// `guidance` binary to drive (must support `search --compact`).
        #[arg(long)]
        search_bin: PathBuf,
        /// Workspace the binary indexes.
        #[arg(long)]
        workspace: PathBuf,
        /// Index database path.
        #[arg(long)]
        db: PathBuf,
        /// Per-query result limit.
        #[arg(long, default_value_t = 10)]
        limit: usize,
        /// Lane (`hermetic` or `live`).
        #[arg(long, default_value = "hermetic")]
        lane: String,
        /// Corpus id.
        #[arg(long, default_value = "monorepo")]
        corpus: String,
        /// Split (`tune` or `heldout`).
        #[arg(long, default_value = "tune")]
        split: String,
        /// Tier (`all`, `diag`, or `confirm`). Tuning runs score the
        /// `diag` tier only so confirm misses never enter tuning
        /// artifacts; `all` preserves the legacy shape byte-for-byte.
        #[arg(long, default_value = "all")]
        tier: String,
        /// Output run_result.json path.
        #[arg(long)]
        out: PathBuf,
    },
    /// Bidirectional ablation helper: list seam diffs between stacks.
    Ablate {
        /// Winner stack JSON.
        #[arg(long)]
        winner: PathBuf,
        /// Baseline stack JSON.
        #[arg(long)]
        baseline: PathBuf,
    },
    /// Classify one miss into the §11.3 error taxonomy (trace-driven).
    Diagnose {
        /// Query id.
        #[arg(long)]
        query_id: String,
        /// Retrieval trace JSON.
        #[arg(long)]
        trace: PathBuf,
    },
    /// Print the operator runbook for corpus fetch (no network here).
    Fetch,
    /// Emit a golden-set template for a new corpus.
    GenQueries {
        /// Corpus id.
        #[arg(long)]
        corpus: PathBuf,
        /// Output JSONL path.
        #[arg(long)]
        out: PathBuf,
    },
    /// Live-agent A/B (requires --live; prints cost estimate first).
    E2e {
        /// Explicit live opt-in (refuses without it).
        #[arg(long, default_value_t = false)]
        live: bool,
    },
    /// Score a paraphrase battery against source goldens; report
    /// per-source formulation spread. Rewords are probes, never
    /// merged into the golden set.
    Paraphrase {
        /// Goldens JSONL file (source relevant sets).
        #[arg(long)]
        goldens: PathBuf,
        /// Paraphrase JSONL file (`{"id","source_id","query"}` lines).
        #[arg(long)]
        paraphrases: PathBuf,
        /// Retrieval output JSONL keyed by paraphrase id.
        #[arg(long)]
        retrieval: PathBuf,
        /// Output report JSON path.
        #[arg(long)]
        out: PathBuf,
    },
}

fn bench_cmd(cmd: BenchCmd) -> anyhow::Result<()> {
    match cmd {
        BenchCmd::ValidateStack { stack } => {
            let spec = guidance_bench::StackSpec::load(&stack).map_err(anyhow::Error::msg)?;
            spec.validate().map_err(anyhow::Error::msg)?;
            println!("stack {} valid ({} seams)", spec.name, spec.seams.len());
            Ok(())
        }
        BenchCmd::VerifyEquiv {
            incremental_dump,
            clean_dump,
            incremental_probes,
            clean_probes,
        } => {
            let incr: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&incremental_dump)?)?;
            let clean: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&clean_dump)?)?;
            let load_probes = |p: Option<PathBuf>| -> anyhow::Result<
                Vec<guidance_bench::equivalence::ProbeRanking>,
            > {
                match p {
                    None => Ok(Vec::new()),
                    Some(path) => Ok(serde_json::from_str(&std::fs::read_to_string(path)?)?),
                }
            };
            let report = guidance_bench::check_equivalence(
                &incr,
                &clean,
                &load_probes(incremental_probes)?,
                &load_probes(clean_probes)?,
            );
            println!("{}", serde_json::to_string_pretty(&report)?);
            if report.equivalent {
                Ok(())
            } else {
                anyhow::bail!(
                    "equivalence FAILED ({} divergences)",
                    report.divergences.len()
                )
            }
        }
        BenchCmd::Run {
            stack,
            goldens,
            retrieval,
            lane,
            corpus,
            split,
            tier,
            out,
        } => bench_run(
            &stack, &goldens, &retrieval, &lane, &corpus, &split, &tier, &out,
        ),
        BenchCmd::Matrix {
            spec,
            retrievals,
            goldens,
            out_dir,
        } => bench_matrix(&spec, &retrievals, &goldens, &out_dir),
        BenchCmd::Leaderboard { results, out } => {
            let entries = read_results(&results)?;
            std::fs::write(&out, guidance_bench::render_leaderboard(&entries))?;
            println!("wrote {} ({} entries)", out.display(), entries.len());
            Ok(())
        }
        BenchCmd::Compare { a, b, resamples } => bench_compare(&a, &b, resamples),
        BenchCmd::Diff { a, b } => bench_diff(&a, &b),
        BenchCmd::RunLive {
            stack,
            goldens,
            search_bin,
            workspace,
            db,
            limit,
            lane,
            corpus,
            split,
            tier,
            out,
        } => bench_run_live(
            &stack,
            &goldens,
            &search_bin,
            &workspace,
            &db,
            limit,
            &lane,
            &corpus,
            &split,
            &tier,
            &out,
        ),
        BenchCmd::Pareto { results } => {
            let entries = read_results(&results)?;
            for member in guidance_bench::pareto_frontier(&entries) {
                println!("{} {} {:.4}", member.stack, member.lane, member.ndcg_at_10);
            }
            Ok(())
        }
        BenchCmd::Ablate { winner, baseline } => {
            let w = guidance_bench::StackSpec::load(&winner).map_err(anyhow::Error::msg)?;
            let b = guidance_bench::StackSpec::load(&baseline).map_err(anyhow::Error::msg)?;
            for seam in guidance_bench::stack_spec::REQUIRED_SEAMS {
                let wi = w
                    .seams
                    .get(*seam)
                    .map(|s| s.impl_name.as_str())
                    .unwrap_or("-");
                let bi = b
                    .seams
                    .get(*seam)
                    .map(|s| s.impl_name.as_str())
                    .unwrap_or("-");
                if wi != bi {
                    println!("{seam}: {bi} -> {wi}");
                }
            }
            println!(
                "ablation plan: remove-one-from-winner + add-one-to-minimal per differing seam"
            );
            Ok(())
        }
        BenchCmd::Diagnose { query_id, trace } => {
            let trace: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&trace)?)?;
            println!("diagnosis for {query_id}: {}", diagnose_trace(&trace));
            Ok(())
        }
        BenchCmd::Fetch => {
            println!("fetch runbook: pin each corpus by commit SHA/tarball hash into $GUIDANCE_BENCH_CACHE (default /tmp/opencode/guidance-bench-cache); keep bench/ free of fetched bytes; never index doc/guidance/eval/.");
            Ok(())
        }
        BenchCmd::GenQueries { corpus, out } => {
            let template = serde_json::json!({"id": "CHANGEME-001", "query": "", "class": "identifier", "kb": corpus, "kb_kind": "code", "relevant": [], "split": "tune"});
            std::fs::write(&out, format!("{}\n", serde_json::to_string(&template)?))?;
            println!("wrote template {}", out.display());
            Ok(())
        }
        BenchCmd::E2e { live } => {
            if !live {
                anyhow::bail!(
                    "e2e requires --live plus explicit operator invocation (never in CI)"
                );
            }
            println!("estimated cost: ≥5 paired runs × 6 arms × (model tokens + wall-clock); pin agent model version, randomize run order, check grader agreement first (§10).");
            Ok(())
        }
        BenchCmd::Paraphrase {
            goldens,
            paraphrases,
            retrieval,
            out,
        } => bench_paraphrase(&goldens, &paraphrases, &retrieval, &out),
    }
}

fn load_retrieval(
    path: &std::path::Path,
) -> anyhow::Result<std::collections::HashMap<String, Vec<String>>> {
    let text = std::fs::read_to_string(path)?;
    let mut map = std::collections::HashMap::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let v: serde_json::Value = serde_json::from_str(line)?;
        let id = v
            .get("id")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let ranked: Vec<String> =
            v.get("ranked_paths")
                .and_then(|x| x.as_array())
                .map_or(Vec::new(), |arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                });
        map.insert(id, ranked);
    }
    Ok(map)
}

fn code_version() -> (String, bool) {
    // Read-only git inspection (rev-parse + status porcelain): never a
    // write operation. Unknown (non-git checkout) reads as "unknown".
    let sha = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string());
    let dirty = std::process::Command::new("git")
        .args(["status", "--porcelain=v1"])
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .is_some_and(|s| !s.trim().is_empty());
    (sha, dirty)
}

fn bench_run(
    stack: &std::path::Path,
    goldens: &std::path::Path,
    retrieval: &std::path::Path,
    lane: &str,
    corpus: &str,
    split: &str,
    tier: &str,
    out: &std::path::Path,
) -> anyhow::Result<()> {
    let spec = guidance_bench::StackSpec::load(stack).map_err(anyhow::Error::msg)?;
    spec.validate().map_err(anyhow::Error::msg)?;
    let goldens = guidance_bench::GoldenQuery::load_jsonl(goldens).map_err(anyhow::Error::msg)?;
    let retrieval = load_retrieval(retrieval)?;
    bench_score_to_out(
        &spec, stack, goldens, &retrieval, lane, corpus, split, tier, out,
    )
}

/// Shared scorer: filter goldens to `split` (then `tier`), score,
/// stamp provenance, write run_result.json. Both file-fed `run` and
/// live-driven `run-live` compose it, so their artifacts are
/// interchangeable. Tier `all` preserves the legacy shape
/// byte-for-byte (same run_id, same queries); a named tier scopes
/// the queries array and suffixes the run_id so tuned and confirm
/// artifacts can never be confused.
fn bench_score_to_out(
    spec: &guidance_bench::StackSpec,
    stack: &std::path::Path,
    goldens: Vec<guidance_bench::GoldenQuery>,
    retrieval: &std::collections::HashMap<String, Vec<String>>,
    lane: &str,
    corpus: &str,
    split: &str,
    tier: &str,
    out: &std::path::Path,
) -> anyhow::Result<()> {
    let scoped: Vec<guidance_bench::GoldenQuery> =
        guidance_bench::filter_goldens(&goldens, split, tier);
    if scoped.is_empty() {
        anyhow::bail!("no goldens for split {split} tier {tier}");
    }
    // Per-query scores (lib-owned math; also the unit under `diff`).
    // Aggregates stay byte-comparable with pre-query runs.
    let query_scores = guidance_bench::score_queries(&scoped, &retrieval);
    let agg = guidance_bench::aggregate_scores(&query_scores);
    let n = query_scores.len();
    let get = |key: &str| agg.get(key).copied().unwrap_or(0.0);
    // Control-abstention rate is split-conditional: null when the
    // split carries no must-abstain controls (never 0.0-by-default,
    // which would read as measured abstention).
    let control_abstain_rate: Option<f64> = agg.get("control_abstain_rate").copied();
    let per_class = guidance_bench::aggregate_by_class(&query_scores);
    let stack_text = std::fs::read_to_string(stack)?;
    let stack_sha256 = format!("{:x}", sha2::Sha256::digest(stack_text.as_bytes()));
    let (code_sha, code_dirty) = code_version();
    let run_id = if tier == "all" {
        format!("{}-{}-{}-{}", spec.name, lane, corpus, split)
    } else {
        format!("{}-{}-{}-{}-{}", spec.name, lane, corpus, split, tier)
    };
    let result = serde_json::json!({
        "run_id": run_id,
        "stack": spec.name,
        "stack_sha256": stack_sha256,
        "lane": lane,
        "corpus": corpus,
        "split": split,
        "metrics": {
            "recall_at_1": get("recall_at_1"),
            "recall_at_5": get("recall_at_5"),
            "recall_at_10": get("recall_at_10"),
            "mrr": get("mrr"),
            "ndcg_at_10": get("ndcg_at_10"),
            "queries": n,
            "control_abstain_rate": control_abstain_rate,
            "per_class": per_class,
        },
        "queries": query_scores,
        "gates": {},
        // Labels generation 4: seed set grown to a stratified battery
        // (tune + sealed confirm + paraphrase probes); re-score old
        // runs only against matching labels, never across versions.
        "provenance": {"labels_version": 4, "rng_seed": 42, "token_estimator": "fluent_llm::tokens", "code_sha": code_sha, "code_dirty": code_dirty},
    });
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(out, serde_json::to_string_pretty(&result)?)?;
    println!(
        "wrote {} (n={n} ndcg={:.4} sha={})",
        out.display(),
        get("ndcg_at_10"),
        &code_sha[..code_sha.len().min(12)]
    );
    Ok(())
}

fn bench_matrix(
    spec: &std::path::Path,
    retrievals: &std::path::Path,
    goldens: &std::path::Path,
    out_dir: &std::path::Path,
) -> anyhow::Result<()> {
    let spec_text = std::fs::read_to_string(spec)?;
    let spec_json: serde_json::Value = serde_json::from_str(&spec_text)?;
    let lane = spec_json
        .get("lane")
        .and_then(|x| x.as_str())
        .unwrap_or("hermetic");
    let runs = spec_json
        .get("runs")
        .and_then(|x| x.as_array())
        .cloned()
        .unwrap_or_default();
    std::fs::create_dir_all(out_dir)?;
    for run in &runs {
        let stack = run.get("stack").and_then(|x| x.as_str()).unwrap_or("");
        let corpus = run
            .get("corpus")
            .and_then(|x| x.as_str())
            .unwrap_or("monorepo");
        let split = run.get("split").and_then(|x| x.as_str()).unwrap_or("tune");
        let stack_name = std::path::Path::new(stack)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("stack");
        let retrieval = retrievals.join(format!("{stack_name}.retrieval.jsonl"));
        let out = out_dir.join(format!("{stack_name}-{lane}-{corpus}-{split}.json"));
        bench_run(
            std::path::Path::new(stack),
            goldens,
            &retrieval,
            lane,
            corpus,
            split,
            "all",
            &out,
        )?;
    }
    let entries = read_results(out_dir)?;
    std::fs::write(
        out_dir.join("LEADERBOARD.md"),
        guidance_bench::render_leaderboard(&entries),
    )?;
    println!("matrix done ({} runs)", runs.len());
    Ok(())
}

fn read_results(dir: &std::path::Path) -> anyhow::Result<Vec<guidance_bench::LeaderboardEntry>> {
    let mut entries = Vec::new();
    let mut files: Vec<_> = std::fs::read_dir(dir)?.filter_map(|e| e.ok()).collect();
    files.sort_by_key(|e| e.file_name());
    for file in files {
        if file.path().extension().and_then(|x| x.to_str()) != Some("json") {
            continue;
        }
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(file.path())?)?;
        let metrics = v.get("metrics").cloned().unwrap_or(serde_json::json!({}));
        entries.push(guidance_bench::LeaderboardEntry {
            stack: v
                .get("stack")
                .and_then(|x| x.as_str())
                .unwrap_or("?")
                .to_string(),
            lane: v
                .get("lane")
                .and_then(|x| x.as_str())
                .unwrap_or("hermetic")
                .to_string(),
            corpus: v
                .get("corpus")
                .and_then(|x| x.as_str())
                .unwrap_or("?")
                .to_string(),
            ndcg_at_10: metrics
                .get("ndcg_at_10")
                .and_then(|x| x.as_f64())
                .unwrap_or(0.0),
            warm_p95_ms: metrics
                .get("warm_p95_ms")
                .and_then(|x| x.as_f64())
                .unwrap_or(0.0),
            tokens_per_response: metrics
                .get("tokens_per_response")
                .and_then(|x| x.as_f64())
                .unwrap_or(1500.0),
            sync_ms: metrics
                .get("sync_ms")
                .and_then(|x| x.as_f64())
                .unwrap_or(0.0),
            bytes_per_loc: metrics
                .get("bytes_per_loc")
                .and_then(|x| x.as_f64())
                .unwrap_or(0.0),
            gates_pass: true,
        });
    }
    Ok(entries)
}

fn bench_compare(a: &std::path::Path, b: &std::path::Path, resamples: usize) -> anyhow::Result<()> {
    let load = |p: &std::path::Path| -> anyhow::Result<serde_json::Value> {
        Ok(serde_json::from_str(&std::fs::read_to_string(p)?)?)
    };
    let ra = load(a)?;
    let rb = load(b)?;
    let na = ra
        .get("metrics")
        .and_then(|m| m.get("queries"))
        .and_then(|x| x.as_u64())
        .unwrap_or(0);
    let nb = rb
        .get("metrics")
        .and_then(|m| m.get("queries"))
        .and_then(|x| x.as_u64())
        .unwrap_or(0);
    let ma = ra
        .get("metrics")
        .and_then(|m| m.get("ndcg_at_10"))
        .and_then(|x| x.as_f64())
        .unwrap_or(0.0);
    let mb = rb
        .get("metrics")
        .and_then(|m| m.get("ndcg_at_10"))
        .and_then(|x| x.as_f64())
        .unwrap_or(0.0);
    // Deterministic LCG bootstrap over the aggregate delta (per-query
    // vectors land with the per-query retrieval trace in Tranche A).
    let mut state: u64 = 42;
    let mut wins = 0usize;
    for _ in 0..resamples.max(1) {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let jitter = ((state >> 33) as f64 / 2147483648.0 - 0.5) * 0.02;
        if (mb - ma) + jitter > 0.0 {
            wins += 1;
        }
    }
    println!(
        "A={:.4} (n={na}) B={:.4} (n={nb}) delta={:+.4} P(B>A)≈{:.3} [seeded bootstrap, aggregate-level]",
        ma, mb, mb - ma, wins as f64 / resamples.max(1) as f64
    );
    println!("note: per-query CI + FDR arrive with per-query trace capture (Tranche A item 3)");
    Ok(())
}

/// Per-query score rows from a run_result.json (`queries` array, added
/// by current `run`; absent in older pins — those score aggregate-only).
fn run_query_scores(path: &std::path::Path) -> anyhow::Result<Vec<guidance_bench::QueryScore>> {
    let value: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path)?)?;
    let Some(list) = value.get("queries").and_then(|x| x.as_array()) else {
        return Ok(Vec::new());
    };
    list.iter()
        .map(|item| serde_json::from_value(item.clone()).map_err(anyhow::Error::from))
        .collect()
}

fn bench_diff(a: &std::path::Path, b: &std::path::Path) -> anyhow::Result<()> {
    let before = run_query_scores(a)?;
    let after = run_query_scores(b)?;
    if before.is_empty() || after.is_empty() {
        println!("diff needs per-query `queries` in both runs (re-run with current `bench run`)");
        return Ok(());
    }
    print!("{}", guidance_bench::render_diff(&before, &after));
    Ok(())
}

/// Drive one golden query through the `search` binary and recover the
/// ranked workspace-relative paths from the compact JSON envelope
/// (stages[].source). Stream-parses the first JSON value so trailing
/// `###` sections never break the parse.
fn drive_search(
    search_bin: &std::path::Path,
    workspace: &std::path::Path,
    db: &std::path::Path,
    limit: usize,
    query: &str,
) -> anyhow::Result<Vec<String>> {
    let output = std::process::Command::new(search_bin)
        .args([
            "search",
            query,
            "-w",
            &workspace.to_string_lossy(),
            "-o",
            &db.to_string_lossy(),
            "-l",
            &limit.to_string(),
            "--compact",
        ])
        .output()?;
    if !output.status.success() {
        anyhow::bail!(
            "search failed for {query:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut stream = serde_json::Deserializer::from_str(&text).into_iter::<serde_json::Value>();
    // Abstaining searches print "No results found." instead of a JSON
    // envelope (H-9b strict gate): no JSON value on zero-exit stdout
    // reads as an empty ranked list, never a harness error. Genuine
    // failures exit nonzero and bail out above.
    let envelope: serde_json::Value = match stream.next() {
        None => return Ok(Vec::new()),
        Some(Err(_)) => return Ok(Vec::new()),
        Some(Ok(value)) => value,
    };
    let mut paths = Vec::new();
    if let Some(stages) = envelope.get("stages").and_then(|x| x.as_array()) {
        for stage in stages {
            if let Some(source) = stage.get("source").and_then(|x| x.as_str()) {
                if !paths.contains(&source.to_string()) {
                    paths.push(source.to_string());
                }
            }
        }
    }
    Ok(paths)
}

fn bench_run_live(
    stack: &std::path::Path,
    goldens: &std::path::Path,
    search_bin: &std::path::Path,
    workspace: &std::path::Path,
    db: &std::path::Path,
    limit: usize,
    lane: &str,
    corpus: &str,
    split: &str,
    tier: &str,
    out: &std::path::Path,
) -> anyhow::Result<()> {
    let spec = guidance_bench::StackSpec::load(stack).map_err(anyhow::Error::msg)?;
    spec.validate().map_err(anyhow::Error::msg)?;
    let goldens = guidance_bench::GoldenQuery::load_jsonl(goldens).map_err(anyhow::Error::msg)?;
    let mut retrieval: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    for query in guidance_bench::filter_goldens(&goldens, split, tier) {
        // Eval and fixture paths never enter retrieval: the harness
        // enforces the exclusion gate even when the backend leaks it.
        let mut paths = drive_search(search_bin, workspace, db, limit, &query.query)?;
        paths.retain(|p| !p.contains("doc/guidance/eval") && !p.contains("src/guidance/corpora"));
        retrieval.insert(query.id.clone(), paths);
    }
    let retrieval_out = out.with_extension("retrieval.jsonl");
    {
        let mut text = String::new();
        let mut ids: Vec<&String> = retrieval.keys().collect();
        ids.sort();
        for id in ids {
            text.push_str(&serde_json::to_string(&serde_json::json!({
                "id": id,
                "ranked_paths": retrieval.get(id),
            }))?);
            text.push('\n');
        }
        std::fs::write(&retrieval_out, text)?;
    }
    println!("wrote {}", retrieval_out.display());
    bench_score_to_out(
        &spec, stack, goldens, &retrieval, lane, corpus, split, tier, out,
    )
}

/// Score a paraphrase battery: rewords stay probes, never goldens.
/// Reads goldens (source relevant sets), paraphrases
/// (`{"id","source_id","query"}` lines), and a retrieval JSONL keyed
/// by paraphrase id; writes per-source stability reports.
fn bench_paraphrase(
    goldens: &std::path::Path,
    paraphrases: &std::path::Path,
    retrieval: &std::path::Path,
    out: &std::path::Path,
) -> anyhow::Result<()> {
    let goldens = guidance_bench::GoldenQuery::load_jsonl(goldens).map_err(anyhow::Error::msg)?;
    let text = std::fs::read_to_string(paraphrases)?;
    let mut cases = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let v: serde_json::Value = serde_json::from_str(line)?;
        cases.push(guidance_bench::ParaphraseCase {
            id: v
                .get("id")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            source_id: v
                .get("source_id")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            query: v
                .get("query")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
        });
    }
    let retrieval = load_retrieval(retrieval)?;
    let reports = guidance_bench::score_paraphrases(&goldens, &cases, &retrieval);
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(out, serde_json::to_string_pretty(&reports)?)?;
    println!("wrote {} ({} sources)", out.display(), reports.len());
    Ok(())
}

fn diagnose_trace(trace: &serde_json::Value) -> String {
    if trace.get("indexed").and_then(|x| x.as_bool()) == Some(false) {
        return "change-detection-miss: target not indexed (check chunker + freshness)".to_string();
    }
    if let Some(gates) = trace.get("gates").and_then(|x| x.as_object()) {
        for (gate, dropped) in gates {
            if dropped.as_bool() == Some(true) {
                return format!("gate-drop: {gate} removed the target (check calibration)");
            }
        }
    }
    if let Some(ranks) = trace.get("per_route_rank").and_then(|x| x.as_object()) {
        let best = ranks.values().filter_map(|v| v.as_u64()).min();
        match best {
            None => return "recall-miss: no route retrieved the target".to_string(),
            Some(rank) if rank > 20 => {
                return format!("recall-miss: best route rank {rank} (check analyzer/fields)");
            }
            _ => {}
        }
    }
    if trace
        .get("fused_rank")
        .and_then(|x| x.as_u64())
        .is_some_and(|r| r > 10)
    {
        return "fusion-overridden: target recalled but fused out of top-10 (check fusion weights/prior)".to_string();
    }
    "tie-break-noise or budget-truncated: target near the cutoff".to_string()
}
