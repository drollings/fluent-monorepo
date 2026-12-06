//! Walker-boundary guard: exactly one dispatcher for the ladder path.
//!
//! Regression pin for the collapsed walk: `decision/` must not grow a
//! second walker beside the canonical async walk
//! ([`fluent_wvr::ladder::first_accept_in_order`], used directly by
//! [`decide`](fluent_llm::decision::decide) over its fixed five-rung
//! array). In particular `ComponentCascade` — the old second resolver —
//! must never reappear in `decision/`, and the deleted theatrical layers
//! (graph plan, supervised waves, rung registry, component carriers)
//! must stay deleted: any rung reorder edits the `WALK` array in
//! `ladder.rs` and this pin together, never a plan or a second module.

use std::path::{Path, PathBuf};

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
    // `ComponentCascade` re-resolves already-decided outputs: a second
    // ordered dispatcher. The ladder reads one fixed walk instead — this
    // fails the gate if the cascade comes back.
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
        "second walker in decision/: {hits:?} (extend the fixed walk instead)",
    );
}

#[test]
fn theatrical_layers_stay_deleted() {
    // The collapse removed the graph plan, the supervised waves, the rung
    // registry, and the component carriers: none of these files may return
    // under a new name with the same role.
    let mut present = Vec::new();
    for module in ["dag.rs", "rungs.rs", "wvr.rs", "supervised_ladder.rs"] {
        if decision_dir().join(module).exists() {
            present.push(module);
        }
    }
    assert!(
        present.is_empty(),
        "theatrical layer returned: {present:?} (extend the fixed walk instead)",
    );
    // No source may reference the deleted vocabulary either.
    let mut files = Vec::new();
    rs_files(&decision_dir(), &mut files);
    let mut hits = Vec::new();
    for file in &files {
        for (line_number, line) in code_lines(file) {
            if line.contains("Rung::walk(")
                || line.contains("ladder_plan(")
                || line.contains("Supervision")
                || line.contains("ModelRung")
                || line.contains("SanitizeUnit")
            {
                hits.push(format!("{}:{line_number}: {line}", file.display()));
            }
        }
    }
    assert!(
        hits.is_empty(),
        "deleted ladder vocabulary referenced: {hits:?}",
    );
}

#[test]
fn ladder_walk_order_is_the_five_rung_chain() {
    // Order golden: the fixed `WALK` array in `ladder.rs` walks sanitize
    // → rule → cache → model → fallback. Any rung reorder must update the
    // array and this pin together.
    let path = decision_dir().join("ladder.rs");
    let lines: Vec<String> = code_lines(&path).into_iter().map(|(_, l)| l).collect();
    let walk_start = lines
        .iter()
        .position(|line| line.contains("const WALK"))
        .expect("ladder.rs owns a fixed WALK array");
    let window = lines[walk_start..lines.len().min(walk_start + 10)].join("\n");
    for rung in [
        "LadderRung::Sanitize",
        "LadderRung::Rule",
        "LadderRung::Cache",
        "LadderRung::Model",
        "LadderRung::Fallback",
    ] {
        assert!(window.contains(rung), "WALK must name {rung}: {window}");
    }
    let positions: Vec<usize> = [
        "LadderRung::Sanitize",
        "LadderRung::Rule",
        "LadderRung::Cache",
        "LadderRung::Model",
        "LadderRung::Fallback",
    ]
    .iter()
    .map(|rung| window.find(rung).expect("rung present"))
    .collect();
    let mut ordered = positions.clone();
    ordered.sort_unstable();
    assert_eq!(positions, ordered, "WALK order drifted: {window}");
}

#[test]
fn walk_order_holds_behaviorally() {
    // The order is not just text: a rule win never constructs the model
    // future (rule before model), a cache hit never dials (cache before
    // model), a sanitize refusal is terminal (sanitize first), and a
    // transport failure closes on the static fallback (model before
    // fallback).
    use fluent_llm::decision::{
        Decision, DecisionBreaker, DecisionCache, DecisionError, DecisionTransport, LadderInputs,
        decide,
    };
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn canned(label: &str) -> Decision {
        Decision::from_distribution(
            label,
            vec![(label.to_string(), 1.0)],
            "m".to_string(),
            1,
            5,
            false,
        )
        .expect("canned")
    }
    fn inputs<'a>(
        rule: Option<Decision>,
        cache: &'a DecisionCache,
        breaker: &'a DecisionBreaker,
        transport: &'a DecisionTransport,
        base_url: &'a str,
        prompt: &str,
        fallback: Decision,
    ) -> LadderInputs<'a> {
        LadderInputs {
            rule,
            cache,
            key: "k".to_string(),
            cacheable: true,
            breaker,
            transport,
            base_url,
            model_name: "m",
            prompt: prompt.to_string(),
            fallback,
        }
    }
    // Rule before model: the factory never runs.
    let calls = Arc::new(AtomicUsize::new(0));
    let probe = Arc::clone(&calls);
    let out = fluent_llm::client::block_on(decide(
        inputs(
            Some(canned("RULE")),
            &DecisionCache::try_new(4).expect("cache"),
            &DecisionBreaker::new(3, 60_000).expect("breaker"),
            &DecisionTransport::local_only(),
            "http://127.0.0.1",
            "hello",
            canned("FALLBACK"),
        ),
        move |_| {
            let probe = Arc::clone(&probe);
            async move {
                probe.fetch_add(1, Ordering::SeqCst);
                Ok::<_, DecisionError>(canned("MODEL"))
            }
        },
    ))
    .expect("ladder");
    assert_eq!(out.label, "RULE");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    // Cache before model: a seeded hit never dials.
    let cache = DecisionCache::try_new(4).expect("cache");
    cache.insert("k".to_string(), canned("CACHED"));
    let out = fluent_llm::client::block_on(decide(
        inputs(
            None,
            &cache,
            &DecisionBreaker::new(3, 60_000).expect("breaker"),
            &DecisionTransport::local_only(),
            "http://127.0.0.1",
            "hello",
            canned("FALLBACK"),
        ),
        |_| async { Ok::<_, DecisionError>(canned("MODEL")) },
    ))
    .expect("ladder");
    assert_eq!(out.label, "CACHED");
    // Sanitize first: a refused remote send is terminal, never a fallback.
    let err = fluent_llm::client::block_on(decide(
        inputs(
            None,
            &DecisionCache::try_new(4).expect("cache"),
            &DecisionBreaker::new(3, 60_000).expect("breaker"),
            &DecisionTransport::local_only(),
            "https://llm.example.invalid",
            "hello",
            canned("FALLBACK"),
        ),
        |_| async { Ok::<_, DecisionError>(canned("MODEL")) },
    ))
    .expect_err("refusal is terminal");
    assert!(matches!(err, DecisionError::Rejected(_)));
    // Model before fallback: a transport failure closes on the static win.
    let out = fluent_llm::client::block_on(decide(
        inputs(
            None,
            &DecisionCache::try_new(4).expect("cache"),
            &DecisionBreaker::new(3, 60_000).expect("breaker"),
            &DecisionTransport::local_only(),
            "http://127.0.0.1",
            "hello",
            canned("FALLBACK"),
        ),
        |_| async { Err::<Decision, _>(DecisionError::Unavailable("down".to_string())) },
    ))
    .expect("fallback wins");
    assert_eq!(out.label, "FALLBACK");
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
