#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::registry::SourceRegistry;
use crate::source::{EmptySource, InMemorySource, KnowledgeSource, RankedHit, SourceError};
use crate::taxonomy::{NodeId, Scope, SourceDescriptor};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn descriptor(node: &str) -> SourceDescriptor {
    SourceDescriptor::new(NodeId::new(node), "src", vec!["code".to_string()]).expect("descriptor")
}

fn hits(node: &str, ids: &[(&str, &str, f64)]) -> Vec<RankedHit> {
    ids.iter()
        .enumerate()
        .map(|(i, (id, path, score))| RankedHit::new(&NodeId::new(node), id, path, i + 1, *score))
        .collect()
}

fn budgets() -> FanoutBudgets {
    FanoutBudgets::new(10, Duration::from_secs(5))
}

/// Blocking backend double: sleeps on the calling thread like a real
/// index read would block, so the wall-clock budget has something to
/// truncate.
#[derive(Debug)]
struct SlowSource {
    descriptor: SourceDescriptor,
    delay: Duration,
    hits: Vec<RankedHit>,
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
        Ok(self.hits.clone())
    }
}

/// Failing backend double: the error arm of gate-result travel.
#[derive(Debug)]
struct FailingSource {
    descriptor: SourceDescriptor,
}

impl KnowledgeSource for FailingSource {
    fn node_id(&self) -> &NodeId {
        &self.descriptor.node
    }

    fn describe(&self) -> &SourceDescriptor {
        &self.descriptor
    }

    fn search(&self, _query: &str, _limit: usize) -> Result<Vec<RankedHit>, SourceError> {
        Err(SourceError::Unavailable("backend down".to_string()))
    }
}

#[tokio::test]
async fn all_scope_queries_every_source_in_node_order() {
    let registry = SourceRegistry::new();
    registry
        .register(Arc::new(InMemorySource::new(
            descriptor("b"),
            hits("b", &[("b1", "src/b.rs", 0.9)]),
        )))
        .expect("register b");
    registry
        .register(Arc::new(InMemorySource::new(
            descriptor("a"),
            hits("a", &[("a1", "src/a.rs", 0.9)]),
        )))
        .expect("register a");

    let outcomes = fan_out(&registry, &Scope::all(), "q", &budgets())
        .await
        .expect("fan-out");
    let nodes: Vec<&str> = outcomes.iter().map(|o| o.node.0.as_str()).collect();
    assert_eq!(nodes, vec!["a", "b"]);
    assert!(outcomes.iter().all(|o| !o.abstained && !o.truncated));
}

#[tokio::test]
async fn node_scope_queries_only_that_node() {
    let registry = SourceRegistry::new();
    registry
        .register(Arc::new(InMemorySource::new(
            descriptor("a"),
            hits("a", &[("a1", "src/a.rs", 0.9)]),
        )))
        .expect("register a");
    registry
        .register(Arc::new(InMemorySource::new(
            descriptor("b"),
            hits("b", &[("b1", "src/b.rs", 0.9)]),
        )))
        .expect("register b");

    let outcomes = fan_out(&registry, &Scope::node(NodeId::new("b")), "q", &budgets())
        .await
        .expect("fan-out");
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].node.0, "b");
    assert_eq!(outcomes[0].hits.len(), 1);
}

#[tokio::test]
async fn unknown_node_scope_is_an_explicit_error() {
    let registry = SourceRegistry::new();
    let err = fan_out(
        &registry,
        &Scope::node(NodeId::new("missing")),
        "q",
        &budgets(),
    )
    .await
    .expect_err("unknown scope must fail");
    assert!(matches!(err, crate::registry::RegistryError::Unknown(_)));
}

#[tokio::test]
async fn subtree_scope_filters_paths_and_marks_emptied_abstention() {
    let registry = SourceRegistry::new();
    registry
        .register(Arc::new(InMemorySource::new(
            descriptor("a"),
            hits(
                "a",
                &[("keep", "src/a.rs", 0.9), ("drop", "docs/b.md", 0.8)],
            ),
        )))
        .expect("register a");
    registry
        .register(Arc::new(EmptySource::new(descriptor("b"))))
        .expect("register b");

    let scope = Scope::subtree(NodeId::new("a"), "src");
    let outcomes = fan_out(&registry, &scope, "q", &budgets())
        .await
        .expect("fan-out");
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].node.0, "a");
    assert_eq!(outcomes[0].hits.len(), 1);
    assert_eq!(outcomes[0].hits[0].id, "keep");
    assert!(!outcomes[0].abstained);
}

#[tokio::test]
async fn subtree_scope_marks_fully_filtered_source_abstained() {
    let registry = SourceRegistry::new();
    registry
        .register(Arc::new(InMemorySource::new(
            descriptor("a"),
            hits("a", &[("only-docs", "docs/b.md", 0.8)]),
        )))
        .expect("register a");

    let scope = Scope::subtree(NodeId::new("a"), "src");
    let outcomes = fan_out(&registry, &scope, "q", &budgets())
        .await
        .expect("fan-out");
    assert_eq!(outcomes.len(), 1);
    assert!(outcomes[0].hits.is_empty());
    assert!(outcomes[0].abstained);
    assert!(!outcomes[0].truncated);
    assert!(outcomes[0].error.is_none());
}

#[tokio::test]
async fn empty_source_travels_as_marked_abstention() {
    let registry = SourceRegistry::new();
    registry
        .register(Arc::new(EmptySource::new(descriptor("a"))))
        .expect("register");

    let outcomes = fan_out(&registry, &Scope::all(), "q", &budgets())
        .await
        .expect("fan-out");
    assert_eq!(outcomes.len(), 1);
    assert!(outcomes[0].hits.is_empty());
    assert!(outcomes[0].abstained);
    assert!(!outcomes[0].truncated);
    assert!(outcomes[0].error.is_none());
}

#[tokio::test]
async fn failing_source_travels_as_error_never_silence() {
    let registry = SourceRegistry::new();
    registry
        .register(Arc::new(FailingSource {
            descriptor: descriptor("a"),
        }))
        .expect("register");

    let outcomes = fan_out(&registry, &Scope::all(), "q", &budgets())
        .await
        .expect("fan-out");
    assert_eq!(outcomes.len(), 1);
    assert!(outcomes[0].hits.is_empty());
    assert!(outcomes[0].abstained);
    assert!(!outcomes[0].truncated);
    assert!(matches!(
        outcomes[0].error,
        Some(SourceError::Unavailable(_))
    ));
}

#[tokio::test]
async fn per_source_count_budget_truncates_hits() {
    let registry = SourceRegistry::new();
    registry
        .register(Arc::new(InMemorySource::new(
            descriptor("a"),
            hits(
                "a",
                &[
                    ("h1", "src/1.rs", 0.9),
                    ("h2", "src/2.rs", 0.8),
                    ("h3", "src/3.rs", 0.7),
                    ("h4", "src/4.rs", 0.6),
                    ("h5", "src/5.rs", 0.5),
                ],
            ),
        )))
        .expect("register");
    let tight = FanoutBudgets::new(2, Duration::from_secs(5));

    let outcomes = fan_out(&registry, &Scope::all(), "q", &tight)
        .await
        .expect("fan-out");
    assert_eq!(outcomes[0].hits.len(), 2);
    assert_eq!(outcomes[0].hits[0].id, "h1");
    assert!(!outcomes[0].abstained);
    assert!(!outcomes[0].truncated);
}

#[tokio::test]
async fn slow_source_truncated_fast_sources_unaffected() {
    let registry = SourceRegistry::new();
    registry
        .register(Arc::new(SlowSource {
            descriptor: descriptor("slow"),
            delay: Duration::from_millis(500),
            hits: hits("slow", &[("s1", "src/s.rs", 0.9)]),
        }))
        .expect("register slow");
    registry
        .register(Arc::new(InMemorySource::new(
            descriptor("fast"),
            hits("fast", &[("f1", "src/f.rs", 0.9)]),
        )))
        .expect("register fast");
    let impatient = FanoutBudgets::new(10, Duration::from_millis(50));

    let outcomes = fan_out(&registry, &Scope::all(), "q", &impatient)
        .await
        .expect("fan-out");
    assert_eq!(outcomes.len(), 2);
    let slow = outcomes.iter().find(|o| o.node.0 == "slow").expect("slow");
    assert!(slow.abstained);
    assert!(slow.truncated);
    assert!(matches!(slow.error, Some(SourceError::Unavailable(_))));
    let fast = outcomes.iter().find(|o| o.node.0 == "fast").expect("fast");
    assert_eq!(fast.hits.len(), 1);
    assert!(!fast.abstained);
    assert!(!fast.truncated);
}

#[tokio::test]
async fn repeated_runs_are_identical() {
    let registry = SourceRegistry::new();
    for node in ["b", "a", "c"] {
        registry
            .register(Arc::new(InMemorySource::new(
                descriptor(node),
                hits(node, &[(node, "src/x.rs", 0.5)]),
            )))
            .expect("register");
    }

    let first = fan_out(&registry, &Scope::all(), "q", &budgets())
        .await
        .expect("first");
    let second = fan_out(&registry, &Scope::all(), "q", &budgets())
        .await
        .expect("second");
    assert_eq!(first, second);
    let nodes: Vec<&str> = first.iter().map(|o| o.node.0.as_str()).collect();
    assert_eq!(nodes, vec!["a", "b", "c"]);
}

// ── M6 calibration: control group, chaos group, cap validation ──

/// Nearest-rank percentile over a sample: the calibration reader.
fn percentile(mut samples: Vec<Duration>, pct: f64) -> Duration {
    samples.sort();
    let rank = (samples.len() as f64 * pct / 100.0).ceil() as usize;
    samples[rank.saturating_sub(1).min(samples.len() - 1)]
}

#[tokio::test]
async fn single_source_fanout_adds_no_systematic_latency() {
    // Control group (kill: any regression): one source through the
    // fan-out must answer within a tight allowance of calling that
    // source directly. The allowance is scheduling slop, not a second
    // budget — a serialized or floored fan-out would blow it by
    // orders of magnitude.
    const ITERS: usize = 100;
    const ALLOWANCE: Duration = Duration::from_millis(100);
    let source = Arc::new(InMemorySource::new(
        descriptor("a"),
        hits("a", &[("a1", "src/a.rs", 0.9)]),
    ));
    let registry = SourceRegistry::new();
    registry.register(source.clone()).expect("register");
    let budgets = FanoutBudgets::new(10, Duration::from_secs(5));

    let mut direct = Vec::with_capacity(ITERS);
    let mut fanned = Vec::with_capacity(ITERS);
    for _ in 0..ITERS {
        let start = Instant::now();
        let found = source.search("q", 10).expect("direct");
        direct.push(start.elapsed());
        assert_eq!(found.len(), 1);
        let start = Instant::now();
        let outcomes = fan_out(&registry, &Scope::all(), "q", &budgets)
            .await
            .expect("fan-out");
        fanned.push(start.elapsed());
        assert_eq!(outcomes.len(), 1);
        assert!(!outcomes[0].abstained);
    }
    assert!(percentile(fanned.clone(), 50.0) <= percentile(direct.clone(), 50.0) + ALLOWANCE);
    assert!(percentile(fanned, 99.0) <= percentile(direct, 99.0) + ALLOWANCE);
}

#[tokio::test]
async fn fanout_runs_sources_concurrently_not_sequentially() {
    // Control group, second arm: 8 sources × 200ms can never finish
    // under 1600ms sequentially — the sleeps are real time. Finishing
    // strictly below that floor proves concurrency; the margin is the
    // distance to the impossible, not a tuned threshold.
    let registry = SourceRegistry::new();
    for i in 0..8 {
        let node = format!("n{i}");
        registry
            .register(Arc::new(SlowSource {
                descriptor: descriptor(&node),
                delay: Duration::from_millis(200),
                hits: hits(&node, &[("h", "src/h.rs", 0.9)]),
            }))
            .expect("register");
    }
    let start = Instant::now();
    let outcomes = fan_out(&registry, &Scope::all(), "q", &budgets())
        .await
        .expect("fan-out");
    let elapsed = start.elapsed();
    assert_eq!(outcomes.len(), 8);
    assert!(outcomes.iter().all(|o| !o.abstained && !o.truncated));
    assert!(
        elapsed < Duration::from_millis(1600),
        "fan-out serialized: {elapsed:?}"
    );
}

#[tokio::test]
async fn hung_source_contained_at_timeout_plus_epsilon() {
    // Chaos group (forced, never ignored): one hung source (10s —
    // never, for this test) must not stall the merge past the budget
    // plus scheduling epsilon, and its abstention must be marked.
    let registry = SourceRegistry::new();
    registry
        .register(Arc::new(SlowSource {
            descriptor: descriptor("hung"),
            delay: Duration::from_secs(10),
            hits: hits("hung", &[("h", "src/h.rs", 0.9)]),
        }))
        .expect("register hung");
    registry
        .register(Arc::new(InMemorySource::new(
            descriptor("fast"),
            hits("fast", &[("f1", "src/f.rs", 0.9)]),
        )))
        .expect("register fast");
    let timeout = Duration::from_millis(200);
    let budgets = FanoutBudgets::new(10, timeout);

    let start = Instant::now();
    let outcomes = fan_out(&registry, &Scope::all(), "q", &budgets)
        .await
        .expect("fan-out");
    let elapsed = start.elapsed();
    assert!(
        elapsed < timeout + Duration::from_secs(3),
        "hung source stalled the merge: {elapsed:?}"
    );
    let hung = outcomes.iter().find(|o| o.node.0 == "hung").expect("hung");
    assert!(hung.hits.is_empty());
    assert!(hung.abstained);
    assert!(hung.truncated);
    assert!(matches!(hung.error, Some(SourceError::Unavailable(_))));
    let fast = outcomes.iter().find(|o| o.node.0 == "fast").expect("fast");
    assert_eq!(fast.hits.len(), 1);
    assert!(!fast.abstained && !fast.truncated);
}

#[tokio::test]
async fn concurrency_cap_waves_without_losing_answers() {
    // The cap bounds worker/thread use, not correctness: 8 sources ×
    // 200ms under a cap of 2 waves 4 × 200ms. The lower bound proves
    // the cap engages (uncapped would finish in one wave); the upper
    // bound — strictly below the 1600ms sequential impossibility —
    // proves the waves still overlap correctly.
    let registry = SourceRegistry::new();
    for i in 0..8 {
        let node = format!("w{i}");
        registry
            .register(Arc::new(SlowSource {
                descriptor: descriptor(&node),
                delay: Duration::from_millis(200),
                hits: hits(&node, &[("h", "src/h.rs", 0.9)]),
            }))
            .expect("register");
    }
    let budgets = FanoutBudgets::new(10, Duration::from_secs(10)).with_max_concurrency(2);

    let start = Instant::now();
    let outcomes = fan_out(&registry, &Scope::all(), "q", &budgets)
        .await
        .expect("fan-out");
    let elapsed = start.elapsed();
    assert_eq!(outcomes.len(), 8);
    assert!(outcomes.iter().all(|o| !o.abstained && !o.truncated));
    assert!(
        elapsed >= Duration::from_millis(750),
        "cap did not engage: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_millis(1500),
        "cap over-serialized: {elapsed:?}"
    );
}

#[tokio::test]
async fn zero_cap_degrades_to_one_worker_never_zero() {
    // Defensive total: a zero cap cannot mean zero workers (that
    // would hang the submission); it clamps to one.
    let registry = SourceRegistry::new();
    registry
        .register(Arc::new(InMemorySource::new(
            descriptor("a"),
            hits("a", &[("a1", "src/a.rs", 0.9)]),
        )))
        .expect("register");
    let budgets = FanoutBudgets::new(10, Duration::from_secs(5)).with_max_concurrency(0);
    let outcomes = fan_out(&registry, &Scope::all(), "q", &budgets)
        .await
        .expect("fan-out");
    assert_eq!(outcomes.len(), 1);
    assert!(!outcomes[0].abstained);
}

#[tokio::test]
async fn report_single_source_latency_shape() {
    // Calibration reader for the DECISIONS entry: harvest with
    // `-- --nocapture`. Pins only that fixtures never flake (p99 far
    // below the default budget); the numbers themselves are the
    // p99 × headroom input, not an assertion.
    const ITERS: usize = 200;
    let registry = SourceRegistry::new();
    registry
        .register(Arc::new(InMemorySource::new(
            descriptor("a"),
            hits("a", &[("a1", "src/a.rs", 0.9)]),
        )))
        .expect("register");
    let budgets = FanoutBudgets::default();
    let mut samples = Vec::with_capacity(ITERS);
    for _ in 0..ITERS {
        let start = Instant::now();
        fan_out(&registry, &Scope::all(), "q", &budgets)
            .await
            .expect("fan-out");
        samples.push(start.elapsed());
    }
    let p50 = percentile(samples.clone(), 50.0);
    let p99 = percentile(samples, 99.0);
    eprintln!(
        "CALIBRATION single-source fan_out n={ITERS} p50={p50:?} p99={p99:?} default_timeout={DEFAULT_PER_SOURCE_TIMEOUT:?}"
    );
    assert!(p99 < DEFAULT_PER_SOURCE_TIMEOUT);
}

#[tokio::test]
async fn sweep_cap_knee_over_slow_sources() {
    // Calibration sweep for the DECISIONS entry: correctness pinned
    // for every cap (all 16 answer, none truncated); timings are
    // informational (harvest with `-- --nocapture`), never asserted —
    // asserting on sweep timings would bake this machine's noise in.
    let build = || {
        let registry = SourceRegistry::new();
        for i in 0..16 {
            let node = format!("s{i:02}");
            registry
                .register(Arc::new(SlowSource {
                    descriptor: descriptor(&node),
                    delay: Duration::from_millis(50),
                    hits: hits(&node, &[("h", "src/h.rs", 0.9)]),
                }))
                .expect("register");
        }
        registry
    };
    for cap in [2usize, 4, 8, 16] {
        let registry = build();
        let budgets = FanoutBudgets::new(10, Duration::from_secs(10)).with_max_concurrency(cap);
        let start = Instant::now();
        let outcomes = fan_out(&registry, &Scope::all(), "q", &budgets)
            .await
            .expect("fan-out");
        let elapsed = start.elapsed();
        assert_eq!(outcomes.len(), 16);
        assert!(outcomes.iter().all(|o| !o.abstained && !o.truncated));
        eprintln!("CALIBRATION sweep sources=16 sleep=50ms cap={cap} elapsed={elapsed:?}");
    }
}

#[tokio::test]
async fn overrun_gauge_tracks_inflight_then_clears() {
    // The budget bounds the waiter: the waiter returns before the
    // backend answers, the gauge reads 1 while wedged, and the
    // detached completion clears it — observed, not assumed.
    let registry = SourceRegistry::new();
    registry
        .register(Arc::new(SlowSource {
            descriptor: descriptor("hung"),
            delay: Duration::from_secs(2),
            hits: hits("hung", &[("h", "src/h.rs", 0.9)]),
        }))
        .expect("register hung");
    registry
        .register(Arc::new(InMemorySource::new(
            descriptor("fast"),
            hits("fast", &[("f1", "src/f.rs", 0.9)]),
        )))
        .expect("register fast");
    assert_eq!(registry.inflight_overruns(), 0);
    let budgets = FanoutBudgets::new(10, Duration::from_millis(100));

    let start = Instant::now();
    let outcomes = fan_out(&registry, &Scope::all(), "q", &budgets)
        .await
        .expect("fan-out");
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(1),
        "waiter returned before the 2s backend answered: {elapsed:?}"
    );
    let hung = outcomes.iter().find(|o| o.node.0 == "hung").expect("hung");
    assert!(hung.abstained && hung.truncated);
    assert_eq!(
        registry.inflight_overruns(),
        1,
        "one wedged backend observed in flight"
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if registry.inflight_overruns() == 0 {
            break;
        }
        assert!(Instant::now() < deadline, "gauge stuck above zero");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn clean_run_records_zero_overruns() {
    let registry = SourceRegistry::new();
    registry
        .register(Arc::new(InMemorySource::new(
            descriptor("a"),
            hits("a", &[("a1", "src/a.rs", 0.9)]),
        )))
        .expect("register");
    let outcomes = fan_out(&registry, &Scope::all(), "q", &budgets())
        .await
        .expect("fan-out");
    assert_eq!(outcomes.len(), 1);
    assert!(!outcomes[0].abstained);
    assert_eq!(registry.inflight_overruns(), 0);
}

#[tokio::test]
async fn overrun_count_never_gates_serving_order() {
    // An in-flight overrun is a load signal only: a second wave run
    // while the first overrun is still wedged serves the same order
    // and the same hits as the settled baseline.
    let registry = SourceRegistry::new();
    registry
        .register(Arc::new(InMemorySource::new(
            descriptor("a"),
            hits("a", &[("a1", "src/a.rs", 0.9)]),
        )))
        .expect("register a");
    registry
        .register(Arc::new(SlowSource {
            descriptor: descriptor("b"),
            delay: Duration::from_secs(3),
            hits: hits("b", &[("b1", "src/b.rs", 0.9)]),
        }))
        .expect("register b");
    let solo = fan_out(
        &registry,
        &Scope::node(NodeId::new("a")),
        "q",
        &FanoutBudgets::new(10, Duration::from_secs(5)),
    )
    .await
    .expect("solo");
    assert_eq!(solo.len(), 1);

    let tight = FanoutBudgets::new(10, Duration::from_millis(100));
    let first = fan_out(&registry, &Scope::all(), "q", &tight)
        .await
        .expect("first wave");
    assert!(
        registry.inflight_overruns() >= 1,
        "overrun in flight during the second wave"
    );
    let second = fan_out(&registry, &Scope::all(), "q", &tight)
        .await
        .expect("second wave");
    for outcomes in [&first, &second] {
        let nodes: Vec<&str> = outcomes.iter().map(|o| o.node.0.as_str()).collect();
        assert_eq!(nodes, vec!["a", "b"], "node-id order stands under overrun");
        let a = outcomes.iter().find(|o| o.node.0 == "a").expect("a");
        assert_eq!(a.hits, solo[0].hits, "fast hits identical under overrun");
        let b = outcomes.iter().find(|o| o.node.0 == "b").expect("b");
        assert!(b.abstained && b.truncated);
    }
}
