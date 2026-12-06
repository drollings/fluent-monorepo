//! Submit/drain race coverage: concurrent submitters racing a `drain`
//! must every one resolve `Ok` or `Closed` (never panic, never deadlock),
//! and a drained pool stays `Closed` (idempotent drain).

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

fn runtime() -> Arc<dyn WvrRuntime> {
    crate::tokio_runtime()
}

#[tokio::test]
async fn submit_drain_race_resolves_cleanly() {
    let pool = Arc::new(CreditGatedPool::new(
        runtime(),
        8,
        16,
        |_: usize| async move {},
    ));
    for i in 0..4 {
        pool.submit(i).await.expect("pre-drain submit");
    }
    let mut handles = Vec::new();
    for t in 0..8usize {
        let p = Arc::clone(&pool);
        handles.push(tokio::spawn(async move {
            let mut oks = 0;
            let mut closeds = 0;
            for i in 0..50usize {
                match p.submit(t * 100 + i).await {
                    Ok(()) => oks += 1,
                    Err(PoolError::Closed) => closeds += 1,
                    Err(other) => panic!("unexpected submit error: {other:?}"),
                }
            }
            (oks, closeds)
        }));
    }
    // Let the submitters get going, then drain mid-flight. Drain waits
    // for in-flight snapshots (no deadlock: workers never need the pool
    // mutex), and every racing submit lands Ok or Closed.
    for _ in 0..4 {
        tokio::task::yield_now().await;
    }
    pool.drain().await;
    let mut total_ok = 0;
    for h in handles {
        let (oks, closeds) = h.await.expect("submitter joins");
        assert_eq!(oks + closeds, 50);
        total_ok += oks;
    }
    assert!(total_ok >= 4, "pre-drain submits all ran");
    assert!(matches!(pool.submit(999).await, Err(PoolError::Closed)));
    // Drain is idempotent.
    pool.drain().await;
    assert!(matches!(pool.submit(1000).await, Err(PoolError::Closed)));
}

#[tokio::test]
async fn concurrent_submits_all_succeed_without_drain() {
    let counter = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&counter);
    let pool = Arc::new(CreditGatedPool::new(runtime(), 16, 32, move |_: usize| {
        let c = Arc::clone(&c);
        async move {
            c.fetch_add(1, Ordering::SeqCst);
        }
    }));
    let mut handles = Vec::new();
    for t in 0..8usize {
        let p = Arc::clone(&pool);
        handles.push(tokio::spawn(async move {
            for i in 0..25usize {
                p.submit(t * 100 + i).await.expect("submit");
            }
        }));
    }
    for h in handles {
        h.await.expect("submitter joins");
    }
    // All 200 jobs eventually process (credit released per job).
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    while counter.load(Ordering::SeqCst) < 200 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "only {}/200 jobs processed",
            counter.load(Ordering::SeqCst)
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    pool.drain().await;
}

/// Credit is conserved under concurrent returns: every acquired token comes
/// back exactly once, so after quiescence the balance equals the initial
/// credit — no inflation from racing refills, no leak from dropped submits.
#[tokio::test]
async fn credit_conserved_across_concurrent_returns() {
    let completed = Arc::new(AtomicUsize::new(0));
    let completed_job = Arc::clone(&completed);
    let pool = Arc::new(CreditGatedPool::new(runtime(), 4, 32, move |_: usize| {
        let completed_job = Arc::clone(&completed_job);
        async move {
            completed_job.fetch_add(1, Ordering::SeqCst);
        }
    }));
    let initial = pool.credit_balance_for_tests();
    let mut handles = Vec::new();
    for t in 0..8usize {
        let p = Arc::clone(&pool);
        handles.push(tokio::spawn(async move {
            for i in 0..25usize {
                p.submit(t * 100 + i).await.expect("submit");
            }
        }));
    }
    for h in handles {
        h.await.expect("submitter joins");
    }
    // Drain first: it waits out every worker, so every completion has sent
    // its bump, then folds the channel into the ledger — the balance is
    // exact, not eventually-consistent.
    pool.drain().await;
    assert_eq!(
        pool.credit_balance_for_tests(),
        initial,
        "every acquired token returned exactly once"
    );
}

/// A submitter blocked on exhausted credit still resolves when the pool
/// drains: the drain waits out the in-flight snapshot instead of deadlocking.
#[tokio::test]
async fn drain_rejects_credit_blocked_submitter() {
    // Two barrier rendezvous (never a notify gate, whose wakeup could be
    // lost): the first proves the worker picked the job up, the second
    // holds it parked until the drain is waiting.
    let picked = Arc::new(tokio::sync::Barrier::new(2));
    let picked_job = Arc::clone(&picked);
    let release = Arc::new(tokio::sync::Barrier::new(2));
    let release_job = Arc::clone(&release);
    let ran = Arc::new(AtomicUsize::new(0));
    let ran_job = Arc::clone(&ran);
    let pool = Arc::new(CreditGatedPool::new(runtime(), 1, 8, move |job: usize| {
        let picked_job = Arc::clone(&picked_job);
        let release_job = Arc::clone(&release_job);
        let ran_job = Arc::clone(&ran_job);
        async move {
            // Only the first job barrier-syncs: the second must run straight
            // through (a reused barrier would park it forever).
            if job == 1 {
                picked_job.wait().await;
                release_job.wait().await;
            }
            ran_job.fetch_add(1, Ordering::SeqCst);
        }
    }));
    pool.submit(1).await.expect("first consumes the credit");
    // Rendezvous 1: returns only once the worker picked the job up.
    picked.wait().await;
    // Second submit parks on exhausted credit while the first job waits.
    let p = Arc::clone(&pool);
    let blocked = tokio::spawn(async move { p.submit(2).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(pool.is_blocked(), "second submit blocked on credit");
    // Drain rejects the parked submitter instead of letting it enqueue
    // after shutdown started: close wakes it with `Closed` promptly.
    let p = Arc::clone(&pool);
    let draining = tokio::spawn(async move { p.drain().await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    // Rendezvous 2: release the worker now that the drain is parked.
    tokio::time::timeout(Duration::from_secs(10), release.wait())
        .await
        .expect("worker reaches release");
    tokio::time::timeout(Duration::from_secs(10), draining)
        .await
        .expect("drain returns")
        .expect("drain task joins");
    assert!(
        matches!(
            blocked.await.expect("parked submitter resolves"),
            Err(PoolError::Closed)
        ),
        "parked submitter fails closed"
    );
    assert_eq!(ran.load(Ordering::SeqCst), 1, "only the first job ran");
}
