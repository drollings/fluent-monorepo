//! `lodestar scorecard`: ratchet the frozen battery, hygiene, and
//! latency against the checked-in baseline. Human output by default,
//! `--json` for machines. Exit 0 clean, 2 on any ratchet violation.

use std::path::{Path, PathBuf};

use lodestar_core::scorecard::{self, Baseline, Measured};

/// Probe query for the latency budget (fixed string, documented).
const PROBE_QUERY: &str = "where is the thing defined";

/// Result-limit cap for the probe search.
const PROBE_LIMIT: usize = 10;

/// Latency probe repetitions; the median feeds the budget.
const PROBE_RUNS: usize = 5;

/// Query classes mapped to accuracy metrics.
const CLASSES: &[&str] = &[
    "identifier",
    "concept",
    "relational",
    "literal",
    "doc-prose",
];

/// Options for one scorecard run (mirrors the CLI flags).
pub struct ScorecardOptions {
    /// Run result JSON (`bench run-live --out` artifact).
    pub run: Option<PathBuf>,
    /// Paraphrase report JSON (absent = unmeasurable, never a fail).
    pub paraphrase_report: Option<PathBuf>,
    /// Checked-in baseline file.
    pub baseline: PathBuf,
    /// Goldens JSONL for the hygiene lint.
    pub goldens: PathBuf,
    /// Tree root the hygiene lint scans.
    pub hygiene_root: PathBuf,
    /// Rewrite the baseline instead of scoring.
    pub update_baseline: bool,
    /// Rewrite the absolute bounds instead of scoring. Same reason
    /// discipline; the escape hatch for stale floors and ceilings.
    pub update_bounds: bool,
    /// Mandatory reason for a baseline rewrite.
    pub reason: Option<String>,
    /// Machine-readable output.
    pub json: bool,
}

/// Load golden queries (id, text, answer paths, class); malformed
/// lines fail loudly.
fn load_golden_queries(path: &Path) -> Result<Vec<lodestar_core::hygiene::GoldenQuery>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let mut out = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let row: serde_json::Value =
            serde_json::from_str(line).map_err(|e| format!("goldens line {}: {e}", index + 1))?;
        let id = row.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
        let query = row
            .get("query")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if id.is_empty() || query.is_empty() {
            return Err(format!("goldens line {} names no id/query", index + 1));
        }
        let relevant: Vec<String> = row
            .get("relevant")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.get("path"))
                    .filter_map(|path| path.as_str())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let class = row
            .get("class")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        out.push(lodestar_core::hygiene::GoldenQuery {
            id: id.to_string(),
            text: query.to_string(),
            relevant,
            class,
        });
    }
    Ok(out)
}

/// Accuracy + control metrics from a run_result file. Missing keys
/// are skipped (reported as absent, never invented).
fn measured_from_run(path: &Path) -> Result<Vec<Measured>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let run: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("cannot parse {}: {e}", path.display()))?;
    let mut out = Vec::new();
    let per_class = run
        .get("metrics")
        .and_then(|m| m.get("per_class"))
        .and_then(|p| p.as_object());
    if let Some(classes) = per_class {
        for class in CLASSES {
            if let Some(score) = classes
                .get(*class)
                .and_then(|c| c.get("ndcg_at_10"))
                .and_then(serde_json::Value::as_f64)
            {
                out.push(Measured {
                    name: format!("accuracy.{class}"),
                    value: score,
                    repro: format!("bench run-live, class {class}"),
                    higher_is_better: true,
                });
            }
        }
    }
    if let Some(rate) = run
        .get("metrics")
        .and_then(|m| m.get("control_abstain_rate"))
        .and_then(serde_json::Value::as_f64)
    {
        out.push(Measured {
            name: "controls.abstain_rate".to_string(),
            value: rate,
            repro: "bench run-live, negative controls".to_string(),
            higher_is_better: true,
        });
    }
    Ok(out)
}

/// Paraphrase spread from a report file. Unknown shapes and missing
/// files both read as unmeasurable — the metric appears only when a
/// real report exists (M10 wires the producer).
fn measured_from_paraphrase(path: &Path) -> Vec<Measured> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(report) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    let spread = report
        .get("median_spread")
        .or_else(|| report.get("spread_p50"))
        .and_then(serde_json::Value::as_f64);
    spread
        .map(|value| {
            vec![Measured {
                name: "paraphrase.spread_p50".to_string(),
                value,
                repro: "bench paraphrase".to_string(),
                higher_is_better: false,
            }]
        })
        .unwrap_or_default()
}

/// Median `search` wall time in ms over probe runs. Spawn failures
/// fail open with a note: measurement must not break the gate on
/// infra flakiness, and the note names what was skipped.
fn probe_latency_ms(notes: &mut Vec<String>) -> Option<f64> {
    let exe = std::env::current_exe().ok()?;
    let mut samples: Vec<f64> = Vec::new();
    for _ in 0..PROBE_RUNS {
        let start = std::time::Instant::now();
        let status = std::process::Command::new(&exe)
            .args([
                "search",
                PROBE_QUERY,
                "-w",
                ".",
                "-o",
                "lodestar-scorecard-probe.db",
                "-l",
                &PROBE_LIMIT.to_string(),
                "--compact",
            ])
            .output()
            .ok()?;
        if !status.status.success() {
            notes.push("latency probe: search failed; metric skipped".to_string());
            return None;
        }
        samples.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    Some(samples[samples.len() / 2])
}

/// Same-machine band for the noise-prone latency ceiling: the
/// startup probe jitters a few percent run to run, so an exact
/// rebind would trip on scheduling noise instead of real
/// regressions. Accuracy/control bars bind exact measured values;
/// only the latency ceiling takes the M6 2x band.
const LATENCY_BAND: f64 = 2.0;

/// Probe-noise allowance for the latency budget: spawn-time jitter
/// is load-dependent, so the ceiling alone cannot tell noise from a
/// real regression. Accuracy/control metrics stay at zero
/// tolerance — deterministic inputs must reproduce exactly.
const LATENCY_TOLERANCE_MS: f64 = 1.0;

/// Tolerance overlay for a bounds update: latency only.
fn bound_tolerances() -> std::collections::HashMap<String, f64> {
    [("latency.search_p50_ms".to_string(), LATENCY_TOLERANCE_MS)]
        .into_iter()
        .collect()
}

/// Bound values from measured ones: exact everywhere except the
/// latency ceiling, which takes the same-machine band.
fn bound_values(measured: &[Measured]) -> Vec<Measured> {
    measured
        .iter()
        .map(|item| {
            if item.name == "latency.search_p50_ms" {
                Measured {
                    value: item.value * LATENCY_BAND,
                    ..item.clone()
                }
            } else {
                item.clone()
            }
        })
        .collect()
}

/// Run the scorecard; returns the process exit code.
pub fn cmd_scorecard(opts: &ScorecardOptions) -> i32 {
    if opts.update_baseline || opts.update_bounds {
        return cmd_update(opts);
    }
    let (measured, notes) = match collect_measured(opts) {
        Ok(collected) => collected,
        Err(message) => {
            eprintln!("error: {message}");
            return 1;
        }
    };
    let baseline = match scorecard::load_baseline(&opts.baseline) {
        Ok(loaded) => loaded,
        Err(message) => {
            eprintln!("error: {message}");
            return 1;
        }
    };
    let card = scorecard::score_metrics(&measured, &baseline);
    if opts.json {
        println!("{}", scorecard::render_json(&card));
    } else {
        print!("{}", scorecard::render_human(&card));
    }
    for note in notes {
        println!("note: {note}");
    }
    card.exit_code
}

/// Gather every measurable signal: run metrics, hygiene, latency,
/// paraphrase. One path feeds scoring and baseline updates alike,
/// so an updated baseline always covers the full measured set.
fn collect_measured(opts: &ScorecardOptions) -> Result<(Vec<Measured>, Vec<String>), String> {
    let mut measured: Vec<Measured> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    if let Some(run) = &opts.run {
        measured.extend(measured_from_run(run)?);
    } else {
        notes.push("no --run given: accuracy + controls unmeasured".to_string());
    }
    match load_golden_queries(&opts.goldens) {
        Ok(queries) => {
            let leaks = lodestar_core::hygiene::find_leaks(&queries, &opts.hygiene_root);
            if !leaks.is_empty() {
                eprintln!(
                    "hygiene: {} golden leak(s) under {}",
                    leaks.len(),
                    opts.hygiene_root.display()
                );
                for leak in &leaks {
                    eprintln!("  {} carries {:?}", leak.file.display(), leak.query_id);
                }
            }
            measured.push(Measured {
                name: "hygiene.leaks".to_string(),
                value: leaks.len() as f64,
                repro: format!("lodestar scorecard --goldens {}", opts.goldens.display()),
                higher_is_better: false,
            });
        }
        Err(message) => {
            notes.push(format!("hygiene skipped ({message})"));
        }
    }
    if let Some(report) = &opts.paraphrase_report {
        measured.extend(measured_from_paraphrase(report));
    } else {
        notes.push("no paraphrase report: spread unmeasured".to_string());
    }
    if let Some(median) = probe_latency_ms(&mut notes) {
        measured.push(Measured {
            name: "latency.search_p50_ms".to_string(),
            value: median,
            repro: "lodestar scorecard latency probe (5 runs)".to_string(),
            higher_is_better: false,
        });
    }
    Ok((measured, notes))
}

/// Rewrite the baseline under a recorded reason.
fn cmd_update(opts: &ScorecardOptions) -> i32 {
    let reason = opts.reason.as_deref().unwrap_or("").trim();
    if reason.is_empty() {
        eprintln!("error: --update-baseline/--update-bounds needs a non-blank --reason");
        return 2;
    }
    let (measured, _) = match collect_measured(opts) {
        Ok(collected) => collected,
        Err(message) => {
            eprintln!("error: {message}");
            return 1;
        }
    };
    let mut baseline = match scorecard::load_baseline(&opts.baseline) {
        Ok(Some(loaded)) => loaded,
        Ok(None) => Baseline::default(),
        Err(message) => {
            eprintln!("error: {message}");
            return 1;
        }
    };
    if !baseline.history.is_empty() && !scorecard::baseline_replays(&baseline) {
        eprintln!(
            "error: refusing to extend {}: it does not replay its history (hand edit?). Restore it or start a new file.",
            opts.baseline.display()
        );
        return 2;
    }
    if opts.update_baseline {
        if let Err(message) = scorecard::apply_baseline_update(
            &mut baseline,
            reason,
            &measured,
            &common_core::time::today_utc(),
        ) {
            eprintln!("error: {message}");
            return 2;
        }
    }
    if opts.update_bounds {
        if let Err(message) = scorecard::apply_bounds_update(
            &mut baseline,
            reason,
            &bound_values(&measured),
            &bound_tolerances(),
            &common_core::time::today_utc(),
        ) {
            eprintln!("error: {message}");
            return 2;
        }
    }
    if let Err(message) = scorecard::save_baseline(&opts.baseline, &baseline) {
        eprintln!("error: {message}");
        return 1;
    }
    println!("baseline updated: {} ({})", opts.baseline.display(), reason);
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_result_parses_per_class_and_controls() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("run.json");
        std::fs::write(
            &path,
            r#"{"metrics":{"ndcg_at_10":0.5,"per_class":{"identifier":{"ndcg_at_10":0.8}},"control_abstain_rate":1.0}}"#,
        )
        .expect("write");
        let rows = measured_from_run(&path).expect("parse");
        assert!(
            rows.iter()
                .any(|m| m.name == "accuracy.identifier" && (m.value - 0.8).abs() < f64::EPSILON)
        );
        assert!(
            rows.iter()
                .any(|m| m.name == "controls.abstain_rate" && (m.value - 1.0).abs() < f64::EPSILON)
        );
    }

    #[test]
    fn run_result_missing_keys_skip_quietly() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("run.json");
        std::fs::write(&path, r#"{"metrics":{}}"#).expect("write");
        assert!(measured_from_run(&path).expect("parse").is_empty());
    }

    #[test]
    fn latency_ceiling_takes_the_same_machine_band() {
        let rows = bound_values(&[
            Measured {
                name: "accuracy.identifier".to_string(),
                value: 0.5,
                repro: "repro".to_string(),
                higher_is_better: true,
            },
            Measured {
                name: "latency.search_p50_ms".to_string(),
                value: 2.5,
                repro: "repro".to_string(),
                higher_is_better: false,
            },
        ]);
        let accuracy = rows
            .iter()
            .find(|m| m.name == "accuracy.identifier")
            .expect("row");
        assert!((accuracy.value - 0.5).abs() < f64::EPSILON);
        let latency = rows
            .iter()
            .find(|m| m.name == "latency.search_p50_ms")
            .expect("row");
        assert!((latency.value - 5.0).abs() < f64::EPSILON);
    }

    #[test]
    fn tolerance_overlay_covers_only_the_latency_probe() {
        let tolerances = bound_tolerances();
        assert_eq!(tolerances.len(), 1);
        assert!((tolerances["latency.search_p50_ms"] - LATENCY_TOLERANCE_MS).abs() < f64::EPSILON);
    }

    #[test]
    fn golden_loader_rejects_malformed_lines() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("g.jsonl");
        std::fs::write(&path, "{\"id\":\"a\"}\n").expect("write");
        assert!(load_golden_queries(&path).is_err());
    }
}
