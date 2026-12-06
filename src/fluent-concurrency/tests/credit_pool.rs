use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

fn runtime() -> Arc<dyn WvrRuntime> {
    crate::tokio_runtime()
}

#[tokio::test(start_paused = true)]
async fn credit_one_blocks_second_submit_until_processed() {
    let pool = Arc::new(CreditGatedPool::new(
        runtime(),
        1,
        8,
        |_: usize| async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
        },
    ));
    // The first submit consumes the only credit token while the job runs.
    pool.submit(1).await.expect("first submit");
    // The second submit must block until the first job's `recv()` releases it.
    let p = Arc::clone(&pool);
    let second = tokio::spawn(async move { p.submit(2).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(pool.is_blocked(), "second submit blocked on credit");
    second
        .await
        .expect("second submit completes after credit release")
        .expect("ok");
    assert!(!pool.is_blocked(), "credit released once the job processed");
    pool.drain().await;
}

#[tokio::test(start_paused = true)]
async fn is_blocked_reflects_exhaustion() {
    let pool = Arc::new(CreditGatedPool::new(
        runtime(),
        1,
        8,
        |_: usize| async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
        },
    ));
    assert!(!pool.is_blocked());
    pool.submit(1)
        .await
        .expect("first submit consumes the credit");
    // A second submit must block on the exhausted credit and flip the flag.
    let p = Arc::clone(&pool);
    let second = tokio::spawn(async move { p.submit(2).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(
        pool.is_blocked(),
        "credit exhausted → second submit blocked"
    );
    second.await.expect("second completes").expect("ok");
    assert!(
        !pool.is_blocked(),
        "credit replenished after the job processed"
    );
    pool.drain().await;
}

#[tokio::test(start_paused = true)]
async fn handler_runs_once_and_releases_credit_per_job() {
    let counter = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&counter);
    let pool = Arc::new(CreditGatedPool::new(runtime(), 1, 8, move |_: usize| {
        let c = Arc::clone(&c);
        async move {
            c.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }));
    // With credit 1, each submit proceeds only after the previous job's
    // `recv()` has released its token — the handler runs exactly once per
    // job and replenishes credit each time.
    for i in 0..3 {
        pool.submit(i).await.expect("submit");
        for _ in 0..100 {
            if counter.load(Ordering::SeqCst) > i {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(counter.load(Ordering::SeqCst), i + 1, "job processed");
        assert!(!pool.is_blocked(), "credit released after each job");
    }
    pool.drain().await;
}

#[tokio::test]
async fn drained_pool_returns_closed() {
    let pool = CreditGatedPool::new(runtime(), 4, 8, |_: usize| async move {});
    pool.drain().await;
    assert!(matches!(pool.submit(1).await, Err(PoolError::Closed)));
}

/// `try_submit`-only callers share returned credit without any blocking
/// `send` ever running: once a job completes and releases its token, the
/// next fail-fast submit succeeds instead of spuriously refusing.
#[tokio::test(start_paused = true)]
async fn try_submit_only_reuses_returned_credit() {
    let completed = Arc::new(AtomicUsize::new(0));
    let completed_job = Arc::clone(&completed);
    let pool = Arc::new(CreditGatedPool::new(runtime(), 1, 8, move |_: usize| {
        let completed_job = Arc::clone(&completed_job);
        async move {
            completed_job.fetch_add(1, Ordering::SeqCst);
        }
    }));
    pool.try_submit(1).await.expect("first try_submit");
    // Wait for the job to complete and release its token.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    while completed.load(Ordering::SeqCst) < 1 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "first job never completed"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    // No blocking `send` ran anywhere: the returned token must be visible
    // to the fail-fast path (poll — the release races the test task).
    let mut reused = false;
    for _ in 0..200 {
        if pool.try_submit(2).await.is_ok() {
            reused = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(reused, "returned credit must unblock try_submit");
    pool.drain().await;
}

#[tokio::test(start_paused = true)]
async fn queue_at_capacity_applies_backpressure() {
    // Credit is high so the gate never blocks; a submit that would
    // overflow the tiny queue instead waits for a worker to free a slot.
    // `PoolError::Full` is never returned on the submit path — it is the
    // synchronous `push` fast-path's error (see `pool.rs`).
    let pool = Arc::new(CreditGatedPool::new(
        runtime(),
        100,
        1,
        |_: usize| async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
        },
    ));
    // Three submits: two occupy the workers, one sits in the queue.
    for i in 1..=3 {
        pool.submit(i).await.expect("submit");
    }
    // The fourth submit must wait for a worker slot (never errors).
    let p = Arc::clone(&pool);
    let fourth = tokio::spawn(async move { p.submit(4).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(
        !fourth.is_finished(),
        "submit waits while the queue is full"
    );
    // Once the workers finish, the queued and waiting submits drain.
    tokio::time::sleep(Duration::from_millis(200)).await;
    fourth.await.expect("fourth completes").expect("ok");
    pool.drain().await;
}

/// Credit is conserved across queue-full refusals, cancelled waits, and
/// handler panics: the ledger recovers and `drain` completes.
#[tokio::test]
async fn credit_conserved_across_full_cancel_and_panic() {
    use tokio::sync::Notify;
    let gate = Arc::new(Notify::new());
    let gate_job = Arc::clone(&gate);
    let pool = Arc::new(CreditGatedPool::new(runtime(), 2, 8, move |job: usize| {
        let gate_job = Arc::clone(&gate_job);
        async move {
            if job == 0 {
                gate_job.notified().await;
            }
            assert!(job != 999, "handler panic releases credit");
        }
    }));
    let initial = pool.credit_balance_for_tests();
    // Occupy the worker with a parked job; the next submit consumes the
    // last credit while queueing behind it.
    pool.submit(0).await.expect("first consumes credit");
    pool.submit(1).await.expect("second queues");
    // Queue-full fast path on the inner worker pool refunds its permit.
    // (WorkerPool queue 8 is not full here; credit exhaustion is the
    // Full source: try_submit fails fast without leaking.)
    assert!(matches!(pool.try_submit(2).await, Err(PoolError::Full)));
    assert_eq!(
        pool.credit_balance_for_tests(),
        initial - 2,
        "two outstanding tokens"
    );
    // Cancel a parked credit wait: the permit refunds on drop.
    let p = Arc::clone(&pool);
    let parked = tokio::spawn(async move { p.submit(3).await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    parked.abort();
    let _ = parked.await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    // Release the parked job, then trigger a panicking handler: its
    // guard still releases the token.
    gate.notify_waiters();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let _ = pool.try_submit(999).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    tokio::time::timeout(Duration::from_secs(5), pool.drain())
        .await
        .expect("drain completes promptly");
    assert_eq!(
        pool.credit_balance_for_tests(),
        initial,
        "every token returned exactly once"
    );
}

/// Impossible refill tuning fails at construction instead of deadlocking.
#[tokio::test]
async fn invalid_refill_config_fails_closed() {
    assert!(
        CreditGatedPool::<usize>::try_new_with_config(
            runtime(),
            4,
            8,
            |_: usize| async {},
            CreditGatedConfig {
                min_refill_batch: 8,
                ..Default::default()
            },
        )
        .is_err(),
        "more_after > initial refuses construction"
    );
    assert!(
        CreditGatedPool::<usize>::try_new_with_config(
            runtime(),
            0,
            8,
            |_: usize| async {},
            CreditGatedConfig {
                min_initial_credit: 0,
                min_refill_batch: 0,
                ..Default::default()
            },
        )
        .is_err(),
        "zero refill refuses construction instead of panicking"
    );
    assert!(
        CreditGatedPool::<usize>::try_new_with_config(
            runtime(),
            4,
            8,
            |_: usize| async {},
            CreditGatedConfig::default(),
        )
        .is_ok(),
        "default tuning builds"
    );
}

#[tokio::test(start_paused = true)]
async fn parked_submit_rejected_when_drain_starts() {
    use crate::pool::PoolError;
    // Exhaust the single credit, park a submitter in `acquire_checked`,
    // then drain: the parked submitter must fail closed instead of
    // enqueueing work after the pool started shutting down.
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let s = Arc::clone(&started);
    let r = Arc::clone(&release);
    let pool = Arc::new(CreditGatedPool::new(
        runtime(),
        1,
        8,
        move |_: usize| {
            let s = Arc::clone(&s);
            let r = Arc::clone(&r);
            async move {
                s.notify_one();
                r.notified().await;
            }
        },
    ));
    pool.submit(0).await.expect("first submit consumes credit");
    started.notified().await; // job running, credit exhausted
    let p = Arc::clone(&pool);
    let parked = tokio::spawn(async move { p.submit(1).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(pool.is_blocked(), "second submit parks on credit");
    release.notify_waiters(); // let the job finish...
    pool.drain().await; // ...and shut down while the waiter parks
    assert!(matches!(
        parked.await.expect("waiter joins"),
        Err(PoolError::Closed)
    ));
}
