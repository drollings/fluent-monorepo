//! Walker-boundary guard: exactly one dispatcher per ladder path.
//!
//! Regression pin for the graph-directed walk: `decision/` must not grow
//! a second walker beside the canonical async walk
//! ([`fluent_wvr::ladder::first_accept_in_order`], used by the
//! unsupervised path) and the phased supervised summary read. In
//! particular `ComponentCascade` — the old second resolver — must never
//! reappear in `decision/`, and both drivers must resolve rungs through
//! [`Rung::walk`](fluent_llm::decision::Rung::walk) (plan-ordered), never
//! a parallel hard-coded array or raw `target_names` walk.

use std::path::{Path, PathBuf};

use fluent_llm::decision::{PREFIX_WAVE_SIZE, Rung, ladder_plan};

fn decision_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src/decision")
}

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(dir).expect("read decision dir");
    for entry in entries {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.is_dir() {
            rs_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn code_lines(path: &Path) -> Vec<(usize, String)> {
    let content = std::fs::read_to_string(path).expect("read rs file");
    content
        .lines()
        .enumerate()
        .filter(|(_, line)| {
            let trimmed = line.trim_start();
            !(trimmed.starts_with("//")
                || trimmed.starts_with("///")
                || trimmed.starts_with("//!")
                || trimmed.starts_with('*'))
        })
        .map(|(index, line)| (index + 1, line.to_string()))
        .collect()
}

#[test]
fn no_second_walker_in_decision() {
    // `ComponentCascade` re-resolves already-supervised outputs: a second
    // ordered dispatcher. The supervised path reads the wave summary in
    // rung order instead — this fails the gate if the cascade comes back.
    let mut files = Vec::new();
    rs_files(&decision_dir(), &mut files);
    let mut hits = Vec::new();
    for file in &files {
        for (line_number, line) in code_lines(file) {
            if line.contains("ComponentCascade") {
                hits.push(format!("{}:{line_number}: {line}", file.display()));
            }
        }
    }
    assert!(
        hits.is_empty(),
        "second walker in decision/: {hits:?} (read the supervised summary in rung order instead)",
    );
}

#[test]
fn both_drivers_resolve_rungs_through_plan_order() {
    // Ladder topology has one home (`ladder_plan`); both drivers must ride
    // `ExecutionPlan::order` via `Rung::walk`, never a parallel array or a
    // raw `target_names` walk. This fails if either driver stops consuming
    // the plan.
    for module in ["ladder.rs", "supervised_ladder.rs"] {
        let path = decision_dir().join(module);
        let lines: Vec<String> = code_lines(&path).into_iter().map(|(_, l)| l).collect();
        let uses_walk = lines.iter().any(|line| line.contains("Rung::walk("));
        assert!(
            uses_walk,
            "{module} must resolve rungs through `Rung::walk` (plan-ordered)",
        );
    }
    // No driver walks raw `target_names` (order-ignoring).
    let mut files = Vec::new();
    rs_files(&decision_dir(), &mut files);
    let mut hits = Vec::new();
    for file in &files {
        let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name == "dag.rs" || name == "rungs.rs" {
            continue; // topology home + walk helper own the raw plan.
        }
        for (line_number, line) in code_lines(file) {
            if line.contains("target_names") && !line.contains("debug_assert") {
                hits.push(format!("{}:{line_number}: {line}", file.display()));
            }
        }
    }
    assert!(
        hits.is_empty(),
        "raw `target_names` walk outside the topology home: {hits:?}",
    );
}

#[test]
fn supervised_prefix_wave_is_bounded_by_construction() {
    // Exactly four carriers (sanitize + rule + cache + fallback): the wave
    // cannot grow without updating the constant and this pin together.
    assert_eq!(PREFIX_WAVE_SIZE, 4);
    let plan = ladder_plan();
    assert_eq!(Rung::walk(&plan).count(), PREFIX_WAVE_SIZE + 1);
}

#[test]
fn no_ambient_tokio_spawn_in_production_paths() {
    // All concurrency rides the `Runtime` seam (`SupervisedBatch`,
    // pools, `Scope`); a direct `tokio::spawn` in `src/llm/src` would
    // bypass supervision accounting. Tests may spawn.
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rs_files(&root, &mut files);
    let mut hits = Vec::new();
    for file in &files {
        for (line_number, line) in code_lines(file) {
            if line.contains("tokio::spawn") {
                hits.push(format!("{}:{line_number}", file.display()));
            }
        }
    }
    assert!(
        hits.is_empty(),
        "ambient `tokio::spawn` in production code (use the Runtime seam): {hits:?}",
    );
}

#[test]
fn plan_walk_order_is_the_five_rung_chain() {
    // Topology golden: the resolved plan walks sanitize → rule → cache
    // → model → fallback. Any rung reorder must update the plan, both
    // drivers (via `Rung::walk`), and this pin together.
    let plan = ladder_plan();
    let walked: Vec<Rung> = Rung::walk(&plan).collect();
    assert_eq!(
        walked,
        vec![
            Rung::Sanitize,
            Rung::Rule,
            Rung::Cache,
            Rung::Model,
            Rung::Fallback
        ]
    );
    assert_eq!(plan.order, vec![0, 1, 2, 3, 4]);
}
