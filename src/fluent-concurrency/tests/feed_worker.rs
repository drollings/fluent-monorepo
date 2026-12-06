use super::*;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

fn runtime() -> Arc<dyn WvrRuntime> {
    crate::tokio_runtime()
}

fn config() -> FeedConfig {
    FeedConfig {
        poll_interval_ms: 5,
        batch_size: 4,
        ..Default::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handler_runs_once_per_item_and_credit_released_after_completion() {
    let counter = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&counter);
    let worker = Arc::new(CreditedFeedWorker::new(
        runtime(),
        FeedConfig {
            credit_limit: 1,
            credit_more_after: 1,
            poll_interval_ms: 5,
            ..config()
        },
        move |_: usize| {
            let c = Arc::clone(&c);
            async move {
                tokio::time::sleep(Duration::from_millis(10)).await;
                c.fetch_add(1, AtomicOrdering::SeqCst);
            }
        },
    ));

    // Enqueue through the credit-gated path. With credit 1, the second
    // enqueue must wait for the first item's handler to complete.
    worker.enqueue_with_credit(1).await.expect("first enqueue");
    assert!(!worker.is_blocked(), "credit available after first enqueue");
    let w = Arc::clone(&worker);
    let second = tokio::spawn(async move { w.enqueue_with_credit(2).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(
        worker.is_blocked(),
        "credit exhausted -> second enqueue blocked"
    );
    assert!(
        !second.is_finished(),
        "enqueue must block until the handler releases credit"
    );

    // Starting the worker lets it process item 1; the handler's completion
    // (not the enqueue) releases the token and the blocked enqueue proceeds.
    let handle = worker.start();
    second
        .await
        .expect("blocked enqueue completes")
        .expect("ok");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while counter.load(AtomicOrdering::SeqCst) < 2 {
        assert!(
            std::time::Instant::now() < deadline,
            "both items never processed"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(counter.load(AtomicOrdering::SeqCst), 2, "one run per item");
    assert!(!worker.is_blocked(), "credit released after processing");
    handle.abort();
}

#[ignore = "AUDIT-H10: lossy enqueue-on-full drop is sketch behavior, never blocks nor panics; credit-gated path covers stragglers, drain/reject/capability pins stay green"]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn enqueue_skips_on_full_feed() {
    // Tracked sketch behavior, not a blessed contract: a tiny feed with a
    // handler that never completes — the non-blocking `enqueue` fills the
    // channel then skips (never blocks, never panics). The lossy drop is
    // why the sketch must not ship as public API; ignored so green never
    // blesses the loss.
    let processed = Arc::new(AtomicUsize::new(0));
    let p = Arc::clone(&processed);
    let worker = Arc::new(CreditedFeedWorker::new(
        runtime(),
        FeedConfig {
            queue_capacity: 2,
            credit_limit: 100,
            poll_interval_ms: 5,
            batch_size: 1,
            ..config()
        },
        move |_: usize| {
            let p = Arc::clone(&p);
            async move {
                p.fetch_add(1, AtomicOrdering::SeqCst);
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        },
    ));
    for i in 0..5 {
        worker.enqueue(i);
    }
    // The worker has not started: only `queue_capacity` items are buffered.
    assert_eq!(processed.load(AtomicOrdering::SeqCst), 0, "no handler yet");
    let handle = worker.start();
    // Eventually the buffered items process; the skipped ones are lost by
    // design (the credit-gated path / boot backfill cover stragglers).
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while processed.load(AtomicOrdering::SeqCst) == 0 {
        assert!(std::time::Instant::now() < deadline, "never processed");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backfill_is_bounded_by_feed_capacity() {
    // Backfill with more items than the feed can hold: bounded by the
    // channel capacity (never unbounded growth, never blocks the caller).
    let counter = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&counter);
    let worker = Arc::new(CreditedFeedWorker::new(
        runtime(),
        FeedConfig {
            queue_capacity: 4,
            credit_limit: 100,
            poll_interval_ms: 5,
            batch_size: 2,
            ..config()
        },
        move |_: usize| {
            let c = Arc::clone(&c);
            async move {
                c.fetch_add(1, AtomicOrdering::SeqCst);
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        },
    ));
    worker.backfill(|| (0..100).collect());
    let handle = worker.start();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while counter.load(AtomicOrdering::SeqCst) < 4 {
        assert!(
            std::time::Instant::now() < deadline,
            "only the buffered items process, got {}",
            counter.load(AtomicOrdering::SeqCst)
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        counter.load(AtomicOrdering::SeqCst),
        4,
        "backfill bounded by queue capacity, not the source size"
    );
    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn max_concurrent_bounds_handler_invocations() {
    // max_concurrent = 1: even with many items queued, at most one handler
    // runs at a time (verified by an in-flight counter).
    let in_flight = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let f = Arc::clone(&in_flight);
    let p = Arc::clone(&peak);
    let worker = Arc::new(CreditedFeedWorker::new(
        runtime(),
        FeedConfig {
            queue_capacity: 64,
            credit_limit: 64,
            credit_more_after: 64,
            max_concurrent: 1,
            poll_interval_ms: 5,
            batch_size: 8,
        },
        move |_: usize| {
            let f = Arc::clone(&f);
            let p = Arc::clone(&p);
            async move {
                let cur = f.fetch_add(1, AtomicOrdering::SeqCst) + 1;
                p.fetch_max(cur, AtomicOrdering::SeqCst);
                tokio::time::sleep(Duration::from_millis(10)).await;
                f.fetch_sub(1, AtomicOrdering::SeqCst);
            }
        },
    ));
    for i in 0..16 {
        worker.enqueue(i);
    }
    let handle = worker.start();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while in_flight.load(AtomicOrdering::SeqCst) != 0 || peak.load(AtomicOrdering::SeqCst) < 1 {
        assert!(std::time::Instant::now() < deadline, "never processed");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        peak.load(AtomicOrdering::SeqCst) <= 1,
        "max_concurrent=1 -> peak in-flight {}",
        peak.load(AtomicOrdering::SeqCst)
    );
    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn drain_lets_queued_items_complete_then_exits() {
    let counter = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&counter);
    let worker = Arc::new(CreditedFeedWorker::new(
        runtime(),
        FeedConfig {
            queue_capacity: 32,
            credit_limit: 32,
            credit_more_after: 32,
            poll_interval_ms: 5,
            batch_size: 4,
            ..config()
        },
        move |_: usize| {
            let c = Arc::clone(&c);
            async move {
                c.fetch_add(1, AtomicOrdering::SeqCst);
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        },
    ));
    for i in 0..8 {
        worker.enqueue(i);
    }
    let handle = worker.start();
    // Wait until some items have been consumed, then drain.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while counter.load(AtomicOrdering::SeqCst) == 0 {
        assert!(std::time::Instant::now() < deadline, "never started");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    worker.drain();
    // The loop processes whatever remains in the feed, then exits cleanly.
    tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("drain completes within timeout")
        .expect("no panic");
    assert_eq!((), ());
    assert_eq!(
        counter.load(AtomicOrdering::SeqCst),
        8,
        "drain lets all queued items complete"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn drained_feed_rejects_new_items() {
    let worker = Arc::new(CreditedFeedWorker::new(
        runtime(),
        FeedConfig {
            queue_capacity: 8,
            credit_limit: 8,
            ..config()
        },
        |_: usize| async {},
    ));
    worker.drain();
    worker.enqueue(1); // no-op, never blocks
    assert!(matches!(
        worker.enqueue_with_credit(2).await,
        Err(FeedError::FeedClosed)
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handler_sees_starter_caps_for_gated_io() {
    use std::sync::atomic::AtomicBool;

    use crate::capability::default_capability_set;
    use fluent_wvr::capability::CURRENT_CAPS;

    let gated_ok = Arc::new(AtomicBool::new(false));
    let g = Arc::clone(&gated_ok);
    let worker = Arc::new(CreditedFeedWorker::new(
        runtime(),
        config(),
        move |_: usize| {
            let g = Arc::clone(&g);
            async move {
                // Gated I/O: succeeds only when the handler task observes the
                // starter's capability set (ferried through start → run loop
                // → per-batch scope).
                if crate::io::check_capability(&crate::io::net::NetCapability::new()).is_ok() {
                    g.store(true, AtomicOrdering::SeqCst);
                }
            }
        },
    ));
    CURRENT_CAPS
        .scope(default_capability_set(), async {
            worker.enqueue(7);
            let handle = worker.start();
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !gated_ok.load(AtomicOrdering::SeqCst) {
                assert!(
                    std::time::Instant::now() < deadline,
                    "handler never observed the starter caps"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            handle.abort();
        })
        .await;
    assert!(
        gated_ok.load(AtomicOrdering::SeqCst),
        "gated handler call must succeed under starter caps"
    );
}

/// A zero queue capacity is refused before the channel is created: the
/// shared guard vocabulary names the refusal, and the boundary value one
/// stays accepted.
#[test]
fn feed_config_validate_refuses_zero_queue_capacity() {
    let bad = FeedConfig {
        queue_capacity: 0,
        ..config()
    };
    assert!(bad.validate().is_err());
    assert!(config().validate().is_ok());
}

/// Every zeroable sizing knob is refused, not just the queue: a zero
/// credit budget, refill threshold, concurrency window, or batch size
/// would each stall the drain loop in a different way.
#[test]
fn feed_config_validate_refuses_all_degenerate_bounds() {
    for bad in [
        FeedConfig {
            credit_limit: 0,
            ..config()
        },
        FeedConfig {
            credit_more_after: 0,
            ..config()
        },
        FeedConfig {
            max_concurrent: 0,
            ..config()
        },
        FeedConfig {
            batch_size: 0,
            ..config()
        },
    ] {
        assert!(bad.validate().is_err());
    }
    assert!(config().validate().is_ok());
}

/// Constructing the worker on a zero-capacity config fails fast instead
/// of building a channel that can never carry items.
#[test]
fn feed_worker_new_panics_on_zero_queue_capacity() {
    let bad = FeedConfig {
        queue_capacity: 0,
        ..config()
    };
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            CreditedFeedWorker::new(runtime(), bad, |_: usize| async {})
        }))
        .is_err()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lossy_paths_are_counted_and_explicit_alternatives_exist() {
    let worker = Arc::new(CreditedFeedWorker::new(
        runtime(),
        FeedConfig {
            queue_capacity: 1,
            credit_limit: 1,
            credit_more_after: 1,
            poll_interval_ms: 5,
            batch_size: 1,
            max_concurrent: 1,
        },
        move |_: usize| async move {},
    ));
    assert_eq!(worker.dropped_count(), 0);
    // Fill the single slot, then force drops without starting the drain loop.
    worker.enqueue(1);
    assert!(worker.try_enqueue(2).is_err());
    worker.enqueue(3);
    assert_eq!(worker.dropped_count(), 2);
    // Backpressure path never drops: succeeds once capacity frees.
    let handle = worker.start();
    worker
        .enqueue_wait(10)
        .await
        .expect("wait enqueues without loss");
    assert_eq!(
        worker.dropped_count(),
        2,
        "wait path must not increment drops"
    );
    worker.drain();
    handle.await.expect("drain completes");
}

/// `FeedConfig::default` mirrors the router `TierConfig` load-bearing
/// values: drift here silently retunes every ledger tier worker that
/// copies these numbers, so the defaults are pinned, not just documented.
#[test]
fn feed_config_defaults_match_tier_tuning() {
    let defaults = FeedConfig::default();
    assert_eq!(defaults.queue_capacity, 1024);
    assert_eq!(defaults.credit_limit, 256);
    assert_eq!(defaults.credit_more_after, 8);
    assert_eq!(defaults.max_concurrent, 8);
    assert_eq!(defaults.batch_size, 8);
    assert_eq!(defaults.poll_interval_ms, 100);
}

/// Fallible accessors never panic: `try_sender` goes `None` after drain
/// and `try_start` goes `None` on a second start, where `sender`/`start`
/// would panic.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn feed_worker_fallible_accessors_never_panic() {
    let worker = Arc::new(
        CreditedFeedWorker::try_new(runtime(), config(), |_: usize| async {})
            .expect("valid config builds"),
    );
    assert!(worker.try_sender().is_some());
    let handle = worker.try_start();
    assert!(handle.is_some());
    // Second start is refused, not panicked.
    assert!(worker.try_start().is_none());
    worker.drain();
    assert!(worker.try_sender().is_none());
    if let Some(handle) = handle {
        handle.abort();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn drain_unblocks_credit_parked_producer() {
    // A producer parked in `enqueue_with_credit` must return
    // `FeedClosed` promptly when `drain()` runs while the worker is alive —
    // never strand until a bump that will never come.
    let worker = Arc::new(CreditedFeedWorker::new(
        runtime(),
        FeedConfig {
            credit_limit: 1,
            credit_more_after: 1,
            poll_interval_ms: 5,
            ..config()
        },
        move |_: usize| async move {},
    ));
    worker.enqueue_with_credit(1).await.expect("first enqueue");
    let w = Arc::clone(&worker);
    let parked = tokio::spawn(async move { w.enqueue_with_credit(2).await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(worker.is_blocked(), "second enqueue parks on credit");
    worker.drain();
    let outcome = tokio::time::timeout(Duration::from_secs(5), parked)
        .await
        .expect("parked producer must wake promptly on drain")
        .expect("join");
    assert!(
        matches!(outcome, Err(FeedError::FeedClosed)),
        "parked producer observes drain, got {outcome:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plain_enqueue_never_inflates_credit() {
    // 100 items through the non-credit path must not mint credit: only
    // credit-acquired items earn a `recv` on completion. The probe admits
    // exactly `credit_limit` gated enqueues afterwards — phantom bumps from
    // plain completions would admit more.
    let handled = Arc::new(AtomicUsize::new(0));
    let h = Arc::clone(&handled);
    // Gate: open while the plain items drain, closed to freeze the consumer
    // during the probe so admitted probes cannot release further credit.
    // A `watch` carries the state so late handlers cannot miss the reopen.
    let (gate_tx, gate_rx) = tokio::sync::watch::channel(true);
    let gate_rx_for_handler = gate_rx.clone();
    let worker = Arc::new(CreditedFeedWorker::new(
        runtime(),
        FeedConfig {
            credit_limit: 8,
            credit_more_after: 2,
            batch_size: 8,
            poll_interval_ms: 5,
            ..config()
        },
        move |_: usize| {
            let h = Arc::clone(&h);
            let mut gate_rx = gate_rx_for_handler.clone();
            async move {
                let _ = gate_rx.wait_for(|open| *open).await;
                h.fetch_add(1, AtomicOrdering::SeqCst);
            }
        },
    ));
    for i in 0..100usize {
        worker.try_enqueue(i).expect("feed has room");
    }
    let handle = worker.start();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while handled.load(AtomicOrdering::SeqCst) < 100 {
        assert!(std::time::Instant::now() < deadline, "handlers stall");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // Let the final batch release settle, then freeze the consumer.
    gate_tx.send(false).expect("gate receivers live");
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Probe: at most `credit_limit` gated enqueues may be admitted; the
    // rest must park (no phantom credit from the 100 plain completions).
    let admitted = Arc::new(AtomicUsize::new(0));
    let mut probes = Vec::new();
    for i in 0..20usize {
        let w = Arc::clone(&worker);
        let admitted = Arc::clone(&admitted);
        probes.push(tokio::spawn(async move {
            w.enqueue_with_credit(i).await.ok()?;
            admitted.fetch_add(1, AtomicOrdering::SeqCst);
            Some(())
        }));
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        admitted.load(AtomicOrdering::SeqCst),
        8,
        "only real credit admits gated enqueues"
    );
    // Release the consumer: every probe completes, then drain shuts down.
    gate_tx.send(true).expect("gate receivers live");
    let _ = tokio::time::timeout(Duration::from_secs(10), async {
        for probe in probes {
            let _ = probe.await;
        }
    })
    .await;
    worker.drain();
    handle.await.expect("drain loop exits");
}
