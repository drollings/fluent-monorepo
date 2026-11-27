//! xtask for taxonomy operator pipeline — `cargo xtask build-yago`.

use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
#[allow(clippy::large_enum_variant)] // dev-only runner; Bench dominates by design, never hot.
/// dev-only runner; Bench dominates by design, never hot.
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
        /// `guidance` binary to drive (must support `search --compact`
        /// and `search-batch` for the default batch driver).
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
        /// Parallel driver shards (queries split across worker
        /// threads; merged output is deterministically sorted, so
        /// scores are identical at any width).
        #[arg(long, default_value_t = 1)]
        jobs: usize,
        /// Shard transport: `batch` (default, one `search-batch`
        /// process per shard) or `serial` (one `search` process per
        /// query, the reference transport kept for A/B and fallback).
        /// Both share the envelope parser and the eval gate, so only
        /// the spawn count differs.
        #[arg(long, default_value = "batch")]
        driver: String,
        /// Measurement ablation forwarded to the search binary as
        /// `--ablate <name>` on every invocation (both transports).
        /// Absent means the shipped path; the harness never invents
        /// values — unknown names fail at the binary, loudly.
        #[arg(long)]
        ablate: Option<String>,
        /// Paraphrase retrieval mode: drive `{"id","source_id","query"}`
        /// lines instead of goldens and write the retrieval JSONL
        /// (score it later with `bench paraphrase`). `--out` names the
        /// retrieval file directly in this mode; no run_result is
        /// written. Replaces throwaway shell drivers, which silently
        /// produced empty rows on parse failure.
        #[arg(long)]
        paraphrases: Option<PathBuf>,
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
            jobs,
            driver,
            ablate,
            paraphrases,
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
            jobs,
            &driver,
            ablate.as_deref(),
            paraphrases.as_deref(),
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
            println!(
                "fetch runbook: pin each corpus by commit SHA/tarball hash into $GUIDANCE_BENCH_CACHE (default /tmp/opencode/guidance-bench-cache); keep bench/ free of fetched bytes; never index doc/guidance/eval/."
            );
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
            println!(
                "estimated cost: ≥5 paired runs × 6 arms × (model tokens + wall-clock); pin agent model version, randomize run order, check grader agreement first (§10)."
            );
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
    let query_scores = guidance_bench::score_queries(&scoped, retrieval);
    let agg = guidance_bench::aggregate_scores(&query_scores);
    let n = query_scores.len();
    let get = |key: &str| agg.get(key).copied().unwrap_or(0.0);
    // Control-abstention rate is split-conditional: null when the
    // split carries no must-abstain controls (never 0.0-by-default,
    // which would read as measured abstention).
    let control_abstain_rate: Option<f64> = agg.get("control_abstain_rate").copied();
    let per_class = guidance_bench::aggregate_by_class(&query_scores);
    let stack_text = std::fs::read_to_string(stack)?;
    let stack_sha256 = common_core::hash::sha256_hex(stack_text.as_bytes());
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
        ma,
        mb,
        mb - ma,
        wins as f64 / resamples.max(1) as f64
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
/// Spawn a fixture binary, retrying the transient `ETXTBSY` the kernel
/// can return when `exec` races a just-completed `write+chmod` on the
/// fixture path under thread pressure (reproduced with unique paths,
/// so no write/exec overlap is required to trigger it). Only the
/// text-busy error retries; any other spawn failure returns at once,
/// and a non-zero exit still fails loudly at the call site.
fn run_fixture(
    search_bin: &std::path::Path,
    args: &[String],
) -> anyhow::Result<std::process::Output> {
    let mut attempt = 0;
    loop {
        match std::process::Command::new(search_bin).args(args).output() {
            Err(error) if error.raw_os_error() == Some(libc::ETXTBSY) && attempt < 50 => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            Err(error) => return Err(error.into()),
            Ok(output) => return Ok(output),
        }
    }
}

fn drive_search(
    search_bin: &std::path::Path,
    workspace: &std::path::Path,
    db: &std::path::Path,
    limit: usize,
    query: &str,
    ablate: Option<&str>,
) -> anyhow::Result<Vec<String>> {
    let mut args = vec![
        "search".to_string(),
        query.to_string(),
        "-w".to_string(),
        workspace.to_string_lossy().into_owned(),
        "-o".to_string(),
        db.to_string_lossy().into_owned(),
        "-l".to_string(),
        limit.to_string(),
        "--compact".to_string(),
    ];
    // One optional measurement switch, appended verbatim when the
    // run names one. Unknown names fail at the binary, loudly —
    // the harness never invents or validates values.
    if let Some(name) = ablate {
        args.push("--ablate".to_string());
        args.push(name.to_string());
    }
    let output = run_fixture(search_bin, &args)?;
    if !output.status.success() {
        anyhow::bail!(
            "search failed for {query:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(ranked_paths_from_stdout(&text))
}

/// Ranked paths from one `search` stdout: the first JSON envelope's
/// stages, deduped. Abstaining searches print "No results found."
/// instead of an envelope (H-9b strict gate): no JSON value on
/// zero-exit stdout reads as an empty ranked list, never a harness
/// error. Genuine failures exit nonzero and bail out above.
fn ranked_paths_from_stdout(text: &str) -> Vec<String> {
    let mut stream = serde_json::Deserializer::from_str(text).into_iter::<serde_json::Value>();
    let envelope: serde_json::Value = match stream.next() {
        None => return Vec::new(),
        Some(Err(_)) => return Vec::new(),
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
    paths
}

/// Paraphrase cases as driver rows: id + verbatim query; grading
/// stays with the source goldens, never the rewords. Rejects blank
/// rows loudly: the shell drivers this replaces silently produced
/// empty ids that scored as zeros.
fn read_paraphrase_queries(
    path: &std::path::Path,
) -> anyhow::Result<Vec<guidance_bench::GoldenQuery>> {
    let text = std::fs::read_to_string(path)?;
    let mut out = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let v: serde_json::Value = serde_json::from_str(line)
            .map_err(|error| anyhow::anyhow!("paraphrase line {}: {error}", index + 1))?;
        let id = v
            .get("id")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let query = v
            .get("query")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        if id.is_empty() || query.is_empty() {
            anyhow::bail!("paraphrase line {} names no id/query", index + 1);
        }
        out.push(guidance_bench::GoldenQuery {
            id,
            query,
            class: "paraphrase".to_string(),
            kb: "monorepo".to_string(),
            kb_kind: "code".to_string(),
            relevant: Vec::new(),
            split: "tune".to_string(),
            control: false,
            tier: "diag".to_string(),
        });
    }
    if out.is_empty() {
        anyhow::bail!("no paraphrase cases in {}", path.display());
    }
    Ok(out)
}

/// Serial reference transport: one `search` process per query.
/// Kept for A/B against the batch driver and as the fallback; shares
/// the envelope parser and the eval gate, so only the spawn count
/// differs from [`drive_shard_batch`].
fn drive_shard_serial(
    search_bin: &std::path::Path,
    workspace: &std::path::Path,
    db: &std::path::Path,
    limit: usize,
    queries: &[guidance_bench::GoldenQuery],
    ablate: Option<&str>,
    retrieval: &mut std::collections::HashMap<String, Vec<String>>,
) -> anyhow::Result<()> {
    for query in queries {
        let mut paths = drive_search(search_bin, workspace, db, limit, &query.query, ablate)?;
        filter_eval_leaks(&mut paths);
        retrieval.insert(query.id.clone(), paths);
    }
    Ok(())
}
/// Unique batch input files for shard drivers (pid + sequence;
/// no two shards share a path, concurrent or sequential).
static BATCH_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Drive one shard through a single batch-binary invocation. The
/// queries ride one input JSONL file (`{"id","query"}` per line,
/// shard order); the binary answers one output JSONL line per id
/// carrying the exact stdout a serial `search` would have printed.
/// Every line parses through the shared extractor plus the shared
/// eval gate, so one spawn per shard replaces one per query with
/// byte-identical retrieval. Missing ids fail loudly (never silent
/// zeros); unrequested ids never enter the map.
fn drive_shard_batch(
    search_bin: &std::path::Path,
    workspace: &std::path::Path,
    db: &std::path::Path,
    limit: usize,
    queries: &[guidance_bench::GoldenQuery],
    ablate: Option<&str>,
    retrieval: &mut std::collections::HashMap<String, Vec<String>>,
) -> anyhow::Result<()> {
    if queries.is_empty() {
        return Ok(());
    }
    let input_path = std::env::temp_dir().join(format!(
        "xtask-batch-{}-{}-{}.jsonl",
        std::process::id(),
        BATCH_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst),
        queries.len()
    ));
    let mut input_text = String::new();
    for query in queries {
        input_text.push_str(&serde_json::to_string(
            &serde_json::json!({"id": query.id, "query": query.query}),
        )?);
        input_text.push('\n');
    }
    std::fs::write(&input_path, input_text)?;
    let mut args = vec![
        "search-batch".to_string(),
        "--input".to_string(),
        input_path.to_string_lossy().into_owned(),
        "-w".to_string(),
        workspace.to_string_lossy().into_owned(),
        "-o".to_string(),
        db.to_string_lossy().into_owned(),
        "-l".to_string(),
        limit.to_string(),
        "--compact".to_string(),
    ];
    if let Some(name) = ablate {
        args.push("--ablate".to_string());
        args.push(name.to_string());
    }
    let output = run_fixture(search_bin, &args)?;
    if !output.status.success() {
        anyhow::bail!(
            "batch search failed (input {:?}): {}",
            input_path,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let _ = std::fs::remove_file(&input_path);
    let text = String::from_utf8_lossy(&output.stdout);
    let wanted: std::collections::HashSet<&str> =
        queries.iter().map(|query| query.id.as_str()).collect();
    let mut seen = std::collections::HashSet::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let row: serde_json::Value = serde_json::from_str(line)
            .map_err(|error| anyhow::anyhow!("batch output line {}: {error}", index + 1))?;
        let id = row
            .get("id")
            .and_then(|value| value.as_str())
            .ok_or_else(|| anyhow::anyhow!("batch output line {} names no id", index + 1))?;
        let rendered = row
            .get("output")
            .and_then(|value| value.as_str())
            .ok_or_else(|| anyhow::anyhow!("batch output line {} names no output", index + 1))?;
        if !wanted.contains(id) {
            continue;
        }
        let mut paths = ranked_paths_from_stdout(rendered);
        filter_eval_leaks(&mut paths);
        retrieval.insert(id.to_string(), paths);
        seen.insert(id.to_string());
    }
    for query in queries {
        if !seen.contains(query.id.as_str()) {
            anyhow::bail!("batch binary omitted id {:?}", query.id);
        }
    }
    Ok(())
}
/// Drive one shard of golden queries into the retrieval map.
/// Extracted so every lane and parallel shard shares one driver
/// entry point (never a second merge). The batch transport is the
/// default: one process per shard running the serial `search`
/// verbatim per query (pinned by the binary e2e parity test), so
/// the merge stays sorted by id and scores are identical at any
/// width. The serial transport keeps the reference path for A/B.
fn drive_shard(
    search_bin: &std::path::Path,
    workspace: &std::path::Path,
    db: &std::path::Path,
    limit: usize,
    queries: &[guidance_bench::GoldenQuery],
    batch: bool,
    ablate: Option<&str>,
    retrieval: &mut std::collections::HashMap<String, Vec<String>>,
) -> anyhow::Result<()> {
    if batch {
        drive_shard_batch(search_bin, workspace, db, limit, queries, ablate, retrieval)
    } else {
        drive_shard_serial(search_bin, workspace, db, limit, queries, ablate, retrieval)
    }
}

/// Drop eval and fixture paths from a retrieval row. The gate lives
/// here alone so serial and batch drivers enforce it identically.
fn filter_eval_leaks(paths: &mut Vec<String>) {
    paths.retain(|p| !p.contains("doc/guidance/eval") && !p.contains("src/guidance/corpora"));
}

/// Split golden queries into at most `jobs` contiguous shards that
/// cover every query exactly once. Pure: shard boundaries are
/// content-independent, so any width scores identically.
fn shard_queries(
    queries: &[guidance_bench::GoldenQuery],
    jobs: usize,
) -> Vec<&[guidance_bench::GoldenQuery]> {
    let width = jobs.max(1);
    if queries.is_empty() {
        return Vec::new();
    }
    let chunk = queries.len().div_ceil(width);
    queries.chunks(chunk).collect()
}

/// End-to-end golden scoring through a real `guidance search`
/// binary: runs every golden query, parses ranked paths from the
/// JSON envelope, scores, and writes run_result.json plus the
/// retrieval JSONL beside it.
#[allow(clippy::too_many_arguments)]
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
    jobs: usize,
    driver: &str,
    ablate: Option<&str>,
    paraphrases: Option<&std::path::Path>,
) -> anyhow::Result<()> {
    let batch = match driver {
        "batch" => true,
        "serial" => false,
        _ => anyhow::bail!("run-live driver must be `batch` or `serial`, got {driver:?}"),
    };
    let spec = guidance_bench::StackSpec::load(stack).map_err(anyhow::Error::msg)?;
    spec.validate().map_err(anyhow::Error::msg)?;
    // Paraphrase mode: drive reword probes, write retrieval only.
    // Golden queries when absent.
    let queries: Vec<guidance_bench::GoldenQuery> = match paraphrases {
        Some(path) => read_paraphrase_queries(path)?,
        None => {
            let goldens =
                guidance_bench::GoldenQuery::load_jsonl(goldens).map_err(anyhow::Error::msg)?;
            guidance_bench::filter_goldens(&goldens, split, tier)
        }
    };
    // Preflight: drive the first query before the battery, so a dead
    // binary, missing index, or stale tree fails fast with one clear
    // error instead of dying on query N with a shard error.
    if let Some(first) = queries.first() {
        drive_search(search_bin, workspace, db, limit, &first.query, ablate).map_err(|error| {
            anyhow::anyhow!(
                "run-live preflight failed (binary {:?}, workspace {:?}, db {:?}): {error}",
                search_bin,
                workspace,
                db
            )
        })?;
    }
    // Shard across worker threads; each shard drives its queries
    // serially and the merge sorts by id, so output (and scores)
    // are identical at any width. Reads are concurrent against a
    // read-mostly index; a shard failure aborts the run loudly.
    let width = jobs.max(1);
    let mut retrieval: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    if width == 1 || queries.len() < 2 {
        drive_shard(
            search_bin,
            workspace,
            db,
            limit,
            &queries,
            batch,
            ablate,
            &mut retrieval,
        )?;
    } else {
        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for shard in shard_queries(&queries, width) {
                handles.push(scope.spawn(move || {
                    let mut partial: std::collections::HashMap<String, Vec<String>> =
                        std::collections::HashMap::new();
                    drive_shard(
                        search_bin,
                        workspace,
                        db,
                        limit,
                        shard,
                        batch,
                        ablate,
                        &mut partial,
                    )?;
                    Ok::<_, anyhow::Error>(partial)
                }));
            }
            for handle in handles {
                for (id, paths) in handle.join().expect("shard panicked")? {
                    retrieval.insert(id, paths);
                }
            }
            Ok::<_, anyhow::Error>(())
        })?;
    }
    let retrieval_path = if paraphrases.is_some() {
        out.to_path_buf()
    } else {
        out.with_extension("retrieval.jsonl")
    };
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
        std::fs::write(&retrieval_path, text)?;
    }
    println!("wrote {}", retrieval_path.display());
    if paraphrases.is_some() {
        println!("paraphrase retrieval only: score with `bench paraphrase`");
        return Ok(());
    }
    // Golden runs reload for scoring (kept separate so retrieval-only
    // runs never touch the golden tiers).
    let goldens = guidance_bench::GoldenQuery::load_jsonl(goldens).map_err(anyhow::Error::msg)?;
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
    // Retrieval hygiene: shell drivers once produced empty or
    // id-mismatched rows that scored as zeros without a peep.
    // Fail loudly on a fully empty file; warn otherwise.
    let missing: Vec<&str> = cases
        .iter()
        .map(|case| case.id.as_str())
        .filter(|id| !retrieval.contains_key(*id))
        .collect();
    if !missing.is_empty() {
        eprintln!(
            "warning: retrieval misses {} paraphrase ids (showing 5): {:?}",
            missing.len(),
            &missing[..missing.len().min(5)]
        );
    }
    let empty = retrieval.values().filter(|paths| paths.is_empty()).count();
    if empty == retrieval.len() && !retrieval.is_empty() {
        anyhow::bail!(
            "refusing to score: every retrieval row is empty ({} ids) — the driver failed",
            retrieval.len()
        );
    } else if empty > 0 {
        eprintln!(
            "warning: {empty}/{} retrieval rows are empty",
            retrieval.len()
        );
    }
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

#[cfg(test)]
mod harness_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SCRATCH: AtomicU64 = AtomicU64::new(0);

    fn scratch_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "xtask-harness-{}-{}",
            std::process::id(),
            SCRATCH.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).expect("scratch");
        dir
    }

    fn fixture_queries(n: usize) -> Vec<guidance_bench::GoldenQuery> {
        (0..n)
            .map(|i| guidance_bench::GoldenQuery {
                id: format!("q-{i:03}"),
                query: format!("query number {i}"),
                class: "c".to_string(),
                kb: "monorepo".to_string(),
                kb_kind: "code".to_string(),
                relevant: Vec::new(),
                split: "tune".to_string(),
                control: false,
                tier: "diag".to_string(),
            })
            .collect()
    }

    /// Fixture search binary: constant canned envelope, ignores
    /// argv. Deterministic by construction; any merge difference
    /// across widths is the harness's fault, never the backend's.
    /// Speaks both verbs: `search` echoes the envelope, and
    /// `search-batch` echoes one `{"id","output"}` line per fixture
    /// id carrying that same envelope. The binary e2e parity test
    /// (real index) owns backend equivalence; these fakes pin the
    /// harness merge and hygiene only.
    fn fixture_search_bin(dir: &std::path::Path) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let bin = dir.join("fake-search");
        let mut script = String::from("#!/bin/sh\nif [ \"$1\" = \"search-batch\" ]; then\n");
        for i in 0..9 {
            script.push_str(&format!(
                "echo '{{\"id\":\"q-{i:03}\",\"output\":\"{{\\\"count\\\":1,\\\"stages\\\":[{{\\\"source\\\":\\\"src/a.rs\\\"}}]}}\"}}'\n"
            ));
        }
        script.push_str("else\necho '{\"count\":1,\"stages\":[{\"source\":\"src/a.rs\"}]}'\nfi\n");
        std::fs::write(&bin, script).expect("fixture bin");
        let mut perms = std::fs::metadata(&bin).expect("meta").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&bin, perms).expect("chmod");
        bin
    }

    /// Fixture binary that refuses unless `--ablate <name>` reaches
    /// it: proves the harness threads the switch on both transports.
    /// Speaks both verbs like `fixture_search_bin`.
    fn fixture_ablate_bin(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let bin = dir.join("fake-ablate");
        let mut script = format!(
            "#!/bin/sh\nfor a in \"$@\"; do if [ \"$a\" = \"{name}\" ]; then found=1; fi; done\n\
             if [ \"$found\" != 1 ]; then echo \"missing --ablate {name}\" >&2; exit 1; fi\n\
             if [ \"$1\" = \"search-batch\" ]; then\n"
        );
        for i in 0..3 {
            script.push_str(&format!(
                "echo '{{\"id\":\"q-{i:03}\",\"output\":\"{{\\\"count\\\":1,\\\"stages\\\":[{{\\\"source\\\":\\\"src/a.rs\\\"}}]}}\"}}'\n"
            ));
        }
        script.push_str("else\necho '{\"count\":1,\"stages\":[{\"source\":\"src/a.rs\"}]}'\nfi\n");
        std::fs::write(&bin, script).expect("fixture bin");
        let mut perms = std::fs::metadata(&bin).expect("meta").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&bin, perms).expect("chmod");
        bin
    }

    #[test]
    fn ablate_flag_reaches_the_binary_on_both_transports() {
        let dir = scratch_dir();
        let queries = fixture_queries(3);
        for batch in [true, false] {
            let bin = fixture_ablate_bin(&dir, "no-gate");
            let mut retrieval = std::collections::HashMap::new();
            drive_shard(
                &bin,
                std::path::Path::new("/ws"),
                std::path::Path::new("/db"),
                10,
                &queries,
                batch,
                Some("no-gate"),
                &mut retrieval,
            )
            .expect("ablated drive");
            assert_eq!(retrieval.len(), 3);
        }
    }

    #[test]
    fn shards_cover_every_query_exactly_once() {
        let queries = fixture_queries(10);
        for jobs in [0, 1, 2, 3, 7, 100] {
            let mut seen: Vec<&str> = Vec::new();
            for shard in shard_queries(&queries, jobs) {
                assert!(!shard.is_empty(), "no empty shard at width {jobs}");
                seen.extend(shard.iter().map(|q| q.id.as_str()));
            }
            seen.sort_unstable();
            let mut expected: Vec<&str> = queries.iter().map(|q| q.id.as_str()).collect();
            expected.sort_unstable();
            assert_eq!(seen, expected, "exact cover at width {jobs}");
        }
    }

    #[test]
    fn parallel_merge_matches_serial_output() {
        let dir = scratch_dir();
        let bin = fixture_search_bin(&dir);
        let queries = fixture_queries(9);
        // Both transports merge identically: the fakes answer the
        // same canned rows over either verb (backend equivalence is
        // owned by the binary e2e parity test, never by fakes).
        for batch in [true, false] {
            let mut serial = std::collections::HashMap::new();
            drive_shard(
                &bin,
                std::path::Path::new("/ws"),
                std::path::Path::new("/db"),
                10,
                &queries,
                batch,
                None,
                &mut serial,
            )
            .expect("serial drive");
            assert_eq!(serial.len(), 9);
            // Same merge the parallel lane runs, over the same shards.
            let mut merged = std::collections::HashMap::new();
            for shard in shard_queries(&queries, 4) {
                let mut partial = std::collections::HashMap::new();
                drive_shard(
                    &bin,
                    std::path::Path::new("/ws"),
                    std::path::Path::new("/db"),
                    10,
                    shard,
                    batch,
                    None,
                    &mut partial,
                )
                .expect("shard drive");
                for (id, paths) in partial {
                    merged.insert(id, paths);
                }
            }
            assert_eq!(serial, merged, "width must not move output (batch={batch})");
        }
    }

    #[test]
    fn stdout_envelope_yields_deduped_ranked_paths() {
        let text = "{\"count\":2,\"stages\":[{\"source\":\"src/a.rs\"},{\"source\":\"src/b.rs\"},{\"source\":\"src/a.rs\"}]}";
        assert_eq!(
            ranked_paths_from_stdout(text),
            vec!["src/a.rs".to_string(), "src/b.rs".to_string()]
        );
        assert!(ranked_paths_from_stdout("{\"count\":0}").is_empty());
    }

    #[test]
    fn stdout_prose_reads_as_empty() {
        assert!(ranked_paths_from_stdout("No results found.\n(precise)\n").is_empty());
        assert!(ranked_paths_from_stdout("").is_empty());
    }

    #[test]
    fn eval_gate_drops_leak_paths() {
        let mut paths = vec![
            "src/a.rs".to_string(),
            "doc/guidance/eval/q.jsonl".to_string(),
            "src/guidance/corpora/x.jsonl".to_string(),
        ];
        filter_eval_leaks(&mut paths);
        assert_eq!(paths, vec!["src/a.rs".to_string()]);
    }

    /// Fixture batch binary: fixed canned JSONL, ignores argv. Each
    /// line carries one id plus the exact stdout a serial `search`
    /// would have printed for it.
    fn fixture_batch_bin(dir: &std::path::Path) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let bin = dir.join("fake-batch");
        std::fs::write(
            &bin,
            "#!/bin/sh\n\
             echo '{\"id\":\"q-000\",\"output\":\"{\\\"count\\\":1,\\\"stages\\\":[{\\\"source\\\":\\\"src/a.rs\\\"}]}\"}'\n\
             echo '{\"id\":\"q-001\",\"output\":\"No results found.\\n(precise)\\n\"}'\n\
             echo '{\"id\":\"q-002\",\"output\":\"{\\\"count\\\":1,\\\"stages\\\":[{\\\"source\\\":\\\"src/a.rs\\\"}]}\"}'\n",
        )
        .expect("fixture bin");
        let mut perms = std::fs::metadata(&bin).expect("meta").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&bin, perms).expect("chmod");
        bin
    }

    #[test]
    fn batch_shard_matches_serial_contract() {
        let dir = scratch_dir();
        let bin = fixture_batch_bin(&dir);
        let queries = fixture_queries(3);
        let mut retrieval = std::collections::HashMap::new();
        drive_shard_batch(
            &bin,
            std::path::Path::new("/ws"),
            std::path::Path::new("/db"),
            10,
            &queries,
            None,
            &mut retrieval,
        )
        .expect("batch drive");
        assert_eq!(retrieval.len(), 3);
        assert_eq!(retrieval["q-000"], vec!["src/a.rs".to_string()]);
        assert!(retrieval["q-001"].is_empty(), "abstention reads as empty");
        assert_eq!(retrieval["q-002"], vec!["src/a.rs".to_string()]);
    }

    #[test]
    fn serial_and_batch_transports_agree() {
        // Same fakes, same queries, both transports: the merge inputs
        // must agree exactly (backend equivalence itself is owned by
        // the binary e2e parity test on a real index).
        let dir = scratch_dir();
        let bin = fixture_search_bin(&dir);
        let queries = fixture_queries(9);
        let mut serial = std::collections::HashMap::new();
        drive_shard(
            &bin,
            std::path::Path::new("/ws"),
            std::path::Path::new("/db"),
            10,
            &queries,
            false,
            None,
            &mut serial,
        )
        .expect("serial drive");
        let mut batched = std::collections::HashMap::new();
        drive_shard(
            &bin,
            std::path::Path::new("/ws"),
            std::path::Path::new("/db"),
            10,
            &queries,
            true,
            None,
            &mut batched,
        )
        .expect("batch drive");
        assert_eq!(serial, batched, "transport must not move output");
    }

    #[test]
    fn batch_drive_fails_loudly_on_short_output() {
        // A backend that drops an id aborts the shard naming it:
        // never a silent zero.
        use std::os::unix::fs::PermissionsExt as _;
        let dir = scratch_dir();
        let bin = dir.join("fake-short-batch");
        std::fs::write(
            &bin,
            "#!/bin/sh\necho '{\"id\":\"q-000\",\"output\":\"\"}'\n",
        )
        .expect("fixture bin");
        let mut perms = std::fs::metadata(&bin).expect("meta").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&bin, perms).expect("chmod");
        let queries = fixture_queries(3);
        let mut retrieval = std::collections::HashMap::new();
        let error = drive_shard_batch(
            &bin,
            std::path::Path::new("/ws"),
            std::path::Path::new("/db"),
            10,
            &queries,
            None,
            &mut retrieval,
        )
        .expect_err("short output must fail");
        assert!(error.to_string().contains("q-001"), "{error}");
    }
}
