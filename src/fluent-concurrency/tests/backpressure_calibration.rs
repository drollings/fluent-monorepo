//! Backpressure calibration: must-not-drop controls plus a capacity sweep.
//! The sweep tunes numbers, never the loss-vs-block decision.

use super::*;
use crate::feed_worker::{CreditedFeedWorker, FeedConfig};
use crate::pool::PoolError;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn test_runtime() -> Arc<dyn fluent_wvr::WvrRuntime> {
    crate::tokio_runtime()
}

/// Controls that must NOT drop: credit-gated and wait paths under saturation
/// assert zero drops and eventual delivery.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn controls_never_drop() {
    let worker = Arc::new(CreditedFeedWorker::new(
        test_runtime(),
        FeedConfig {
            queue_capacity: 2,
            credit_limit: 1,
            credit_more_after: 1,
            poll_interval_ms: 5,
            batch_size: 1,
            max_concurrent: 1,
        },
        move |_: usize| async move {},
    ));
    let handle = worker.start();
    // Saturate: credit path blocks instead of dropping.
    for i in 0..5usize {
        worker
            .enqueue_with_credit(i)
            .await
            .expect("credit path never drops");
    }
    worker
        .enqueue_wait(99)
        .await
        .expect("wait path never drops");
    assert_eq!(
        worker.dropped_count(),
        0,
        "credit/wait paths must not increment drops"
    );
    worker.drain();
    handle.await.expect("drain");
    assert_eq!(worker.dropped_count(), 0);
}

/// FailFast never blocks: full queue returns `Err(Full)` immediately.
#[test]
fn failfast_never_blocks() {
    let q = crate::pool::Queue::new(1).expect("capacity");
    q.push(1).expect("first fits");
    let start = Instant::now();
    assert!(matches!(q.push(2), Err(PoolError::Full)));
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "FailFast must not block"
    );
}

/// Wait never drops: `push_wait` delivers under saturation.
#[tokio::test]
async fn wait_never_drops() {
    let q = std::sync::Arc::new(crate::pool::Queue::new(1).expect("capacity"));
    q.push(1).expect("fill");
    let producer = {
        let q = Arc::clone(&q);
        tokio::spawn(async move { q.push_wait(2).await.expect("wait delivers") })
    };
    // Free space; the waiter must deliver, not drop.
    assert_eq!(q.pop().await, Some(1));
    producer.await.expect("producer");
    assert_eq!(q.pop().await, Some(2));
}

/// Treatment sweep: burst load across capacities reports drop rate vs delivery.
/// `DropCounted` stays only on `enqueue`; nothing converts lossy↔blocking.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sweep_reports_drop_rate_vs_capacity() {
    for capacity in [1usize, 4, 16] {
        let worker = Arc::new(CreditedFeedWorker::new(
            test_runtime(),
            FeedConfig {
                queue_capacity: capacity,
                credit_limit: 64,
                credit_more_after: 8,
                poll_interval_ms: 50,
                batch_size: 8,
                max_concurrent: 2,
            },
            move |_: usize| async move {},
        ));
        // Burst without a drain loop: lossy path drops, counted.
        for i in 0..(capacity * 2) {
            worker.enqueue(i);
        }
        let dropped = worker.dropped_count();
        eprintln!("[calibration] capacity={capacity} dropped={dropped}");
        assert!(
            dropped > 0 || capacity >= 16,
            "tiny capacities must show loss (capacity={capacity})"
        );
        // Policy identity: the lossy path is `DropCounted`, never `Wait`.
        // (`Backpressure` is deprecated — allowed here to pin that the
        // deprecated vocabulary still reports its own contract.)
        #[allow(deprecated)]
        {
            assert!(Backpressure::DropCounted.is_lossy());
            assert!(!Backpressure::Wait.is_lossy());
            assert!(!Backpressure::FailFast.is_lossy());
        }
    }
}

/// Threshold calibration: valid refill tunings complete without stalling
/// while hostile ones fail at construction.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn feed_credit_threshold_calibration_control_group() {
    // Valid group: boundary tunings must validate and drain 2x limit.
    for more_after in [1usize, 8] {
        let worker = Arc::new(CreditedFeedWorker::new(
            test_runtime(),
            FeedConfig {
                queue_capacity: 32,
                credit_limit: 8,
                credit_more_after: more_after,
                poll_interval_ms: 5,
                batch_size: 4,
                max_concurrent: 2,
            },
            move |_: usize| async move {},
        ));
        let handle = worker.start();
        for i in 0..16usize {
            tokio::time::timeout(Duration::from_secs(5), worker.enqueue_with_credit(i))
                .await
                .expect("valid tuning never stalls")
                .expect("enqueues");
        }
        worker.drain();
        tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("drains")
            .expect("join");
    }
    assert!(FeedConfig::default().validate().is_ok());
    // Hostile group: refill beyond the limit deadlocks, so construction
    // refuses it; zero bounds refuse for the same liveness reason.
    for bad in [
        FeedConfig {
            credit_limit: 8,
            credit_more_after: 9,
            ..FeedConfig::default()
        },
        FeedConfig {
            credit_limit: 0,
            ..FeedConfig::default()
        },
        FeedConfig {
            credit_more_after: 0,
            ..FeedConfig::default()
        },
    ] {
        assert!(bad.validate().is_err(), "hostile tuning fails closed");
    }
}
