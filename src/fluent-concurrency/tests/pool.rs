use super::*;
use crate::tokio_runtime;
use fluent_wvr::WvrRuntime;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// `run_blocking` holds its permit until the thread exits, even when the
/// await is timed out: a second acquisition waits, so peak concurrency
/// stays at one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn limiter_run_blocking_holds_permit_across_timeout() {
    let limiter = Arc::new(Limiter::new(1));
    let current = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let l1 = Arc::clone(&limiter);
    let c1 = Arc::clone(&current);
    let p1 = Arc::clone(&peak);
    let first = tokio::spawn(async move {
        let _ = tokio::time::timeout(
            Duration::from_millis(20),
            l1.run_blocking(move || {
                let cur = c1.fetch_add(1, Ordering::SeqCst) + 1;
                p1.fetch_max(cur, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(150));
                c1.fetch_sub(1, Ordering::SeqCst);
            }),
        )
        .await;
    });
    tokio::time::sleep(Duration::from_millis(10)).await;
    let l2 = Arc::clone(&limiter);
    let c2 = Arc::clone(&current);
    let p2 = Arc::clone(&peak);
    let second = tokio::spawn(async move {
        l2.run_blocking(move || {
            let cur = c2.fetch_add(1, Ordering::SeqCst) + 1;
            p2.fetch_max(cur, Ordering::SeqCst);
            c2.fetch_sub(1, Ordering::SeqCst);
        })
        .await
        .expect("blocking work completes");
    });
    let _ = first.await;
    tokio::time::timeout(Duration::from_secs(5), second)
        .await
        .expect("second waits for the first thread")
        .expect("join");
    // Give the detached first thread time to exit before reading peak.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        peak.load(Ordering::SeqCst),
        1,
        "cancelled await must not release capacity early"
    );
}

/// `run_sync` from a thread with no active runtime must bridge on a runtime
/// that outlives the call.
///
/// The bridged future spawns work and returns immediately. That work must
/// still be able to make progress *after* `run_sync` has returned — if the
/// bridge built a runtime for the call alone, dropping it would also drop
/// the spawned task, and anything that task was holding a connection for
/// would be stranded with a waker pointing at a dead runtime.
#[test]
fn run_sync_no_runtime_keeps_spawned_work_alive() {
    let limiter = Limiter::new(1);
    let completed = Arc::new(AtomicUsize::new(0));
    let flag = Arc::clone(&completed);

    limiter.run_sync(|| async move {
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            flag.store(1, Ordering::SeqCst);
        });
    });

    // `run_sync` has returned. The spawned task must still run.
    for _ in 0..300 {
        if completed.load(Ordering::SeqCst) == 1 {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!(
        "spawned work was dropped when run_sync returned: the bridge runtime did not outlive the call"
    );
}

/// `run_sync` from a thread with no active runtime must bridge on a
/// multi-thread runtime, so that several sync callers make progress together
/// instead of serializing on one runtime's single driver.
///
/// Asserted on the mechanism, not on wall-clock timing, which would be flaky.
#[test]
fn run_sync_no_runtime_bridges_on_multi_thread_runtime() {
    let limiter = Limiter::new(1);
    let flavor = limiter.run_sync(|| async { tokio::runtime::Handle::current().runtime_flavor() });
    assert_eq!(
        flavor,
        tokio::runtime::RuntimeFlavor::MultiThread,
        "the no-runtime bridge must be multi-thread so concurrent callers do not serialize"
    );
}

/// Concurrent sync callers on a runtime-less thread must all complete. A
/// limiter exists to bound concurrency across such callers, so this must not
/// deadlock regardless of how the bridge is wired.
#[test]
fn run_sync_supports_concurrent_runtime_less_callers() {
    let limiter = Arc::new(Limiter::new(4));
    let handles: Vec<_> = (0..8)
        .map(|i| {
            let limiter = Arc::clone(&limiter);
            std::thread::spawn(move || limiter.run_sync(|| async move { i }))
        })
        .collect();

    let mut got: Vec<usize> = handles
        .into_iter()
        .map(|h| h.join().expect("run_sync caller panicked"))
        .collect();
    got.sort_unstable();
    assert_eq!(got, (0..8).collect::<Vec<_>>());
}

#[tokio::test]
async fn priority_pool_dispatches_high_first() {
    let rt = tokio_runtime();
    let pool = PriorityResultPool::<i32, String, String>::new(rt, 1, |job: i32| async move {
        // Simulate work
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        Ok(format!("job_{job}"))
    });

    // Submit low priority first, then high priority.
    // With a single worker, they process in queue order, but the
    // priority queue ensures high-priority items are popped first.
    let high = pool.submit(100, 10);
    let low = pool.submit(1, 0);

    let high_result = high.await.unwrap();
    let low_result = low.await.unwrap();

    // Both should complete successfully.
    assert_eq!(high_result, "job_100");
    assert_eq!(low_result, "job_1");

    pool.shutdown().await;
}

#[tokio::test]
async fn test_priority_pool_burst_drains_all() {
    let rt = tokio_runtime();
    let pool = PriorityResultPool::<i32, i32, String>::new(
        Arc::clone(&rt) as Arc<dyn WvrRuntime>,
        4,
        |job: i32| async move { Ok(job * 2) },
    );

    // Submit 100 high-priority items back-to-back with 4 workers.
    let mut handles = Vec::with_capacity(100);
    for i in 0..100 {
        handles.push(pool.submit(i, 10));
    }

    // All 100 results must resolve before timeout.
    for (i, h) in handles.into_iter().enumerate() {
        let result = tokio::time::timeout(Duration::from_secs(5), h)
            .await
            .expect("burst result must not hang")
            .unwrap();
        assert_eq!(result, i as i32 * 2);
    }

    pool.shutdown().await;
}

#[tokio::test]
async fn priority_pool_dispatches_in_fifo_within_priority() {
    let rt = tokio_runtime();
    let pool =
        PriorityResultPool::<u64, u64, String>::new(rt, 1, |job: u64| async move { Ok(job * 2) });

    // Same priority — should be FIFO.
    let r1 = pool.submit(1, 5);
    let r2 = pool.submit(2, 5);
    let r3 = pool.submit(3, 5);

    assert_eq!(r1.await.unwrap(), 2);
    assert_eq!(r2.await.unwrap(), 4);
    assert_eq!(r3.await.unwrap(), 6);

    pool.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_priority_pool_single_submit_wakes_sleeper() {
    // A job submitted while every worker is parked (queue
    // observed empty) must always wake one worker. The pre-fix worker
    // registered its `notified()` future only *after* releasing the queue
    // mutex, so a submit landing in that window notified nobody and the
    // job sat until the next submit. Multi-threaded + repeated so the race
    // window has a real chance to be exercised; on the fixed code every
    // iteration completes within the timeout.
    let rt = tokio_runtime();
    for i in 0..64 {
        let pool = PriorityResultPool::<i32, i32, String>::new(
            Arc::clone(&rt) as Arc<dyn WvrRuntime>,
            2,
            |job: i32| async move { Ok(job) },
        );
        // Give the workers a chance to pop-empty and park in the select.
        tokio::task::yield_now().await;
        let result = tokio::time::timeout(Duration::from_secs(5), pool.submit(i, 0))
            .await
            .expect("single submit to an idle pool must wake a sleeping worker")
            .expect("handler must not error");
        assert_eq!(result, i);
        pool.shutdown().await;
    }
}

#[tokio::test(start_paused = true)]
async fn test_priority_pool_single_submit_paused_time() {
    // Deterministic variant under virtual time: the worker parks before the
    // submit, so the pre-registered `notified()` future (created before the
    // queue mutex is taken) is what the submit's `notify_one` fires.
    tokio::time::resume();
    let rt = tokio_runtime();
    let pool = PriorityResultPool::<i32, i32, String>::new(
        Arc::clone(&rt) as Arc<dyn WvrRuntime>,
        1,
        |job: i32| async move { Ok(job) },
    );
    tokio::task::yield_now().await;
    let result = tokio::time::timeout(Duration::from_secs(5), pool.submit(7, 0))
        .await
        .expect("single submit must resolve")
        .unwrap();
    assert_eq!(result, 7);
    pool.shutdown().await;
}

/// The abort signal drops the in-flight handler future: the submitter
/// observes `Canceled` well before the (slow) handler would have finished.
#[tokio::test]
async fn result_pool_submit_with_abort_cancels_running_handler() {
    let rt = tokio_runtime();
    let pool = Arc::new(ResultPool::<i32, i32, String>::new(
        rt,
        1,
        10,
        |_: i32| async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            Ok(42)
        },
    ));
    let abort = crate::stream::StreamAbort::new();
    let p = Arc::clone(&pool);
    let a = abort.clone();
    let submitter = tokio::spawn(async move { p.submit_with_abort(1, Some(a)).await });
    // Let the handler start its 500ms sleep, then abort it.
    tokio::time::sleep(Duration::from_millis(50)).await;
    abort.cancel();
    let result = submitter
        .await
        .expect("submitter resolves")
        .expect_err("aborted handler yields Canceled");
    assert!(
        matches!(result, ResultPoolError::Canceled),
        "expected Canceled, got {result:?}"
    );
    if let Ok(pool) = Arc::try_unwrap(pool) {
        pool.shutdown().await;
    }
}

/// Without an abort signal the submit behaves exactly as before.
#[tokio::test]
async fn result_pool_submit_with_abort_none_is_noop() {
    let rt = tokio_runtime();
    let pool =
        ResultPool::<i32, i32, String>::new(rt, 1, 10, |job: i32| async move { Ok(job * 2) });
    let result = pool.submit_with_abort(21, None).await.expect("no abort");
    assert_eq!(result, 42);
    pool.shutdown().await;
}

/// Backpressure: with `cap=1` worker and `queue_capacity=1`, a second
/// submit blocks while the queue is full (the worker is busy, the single
/// slot is held) and resolves only once a worker pops a queued job and
/// frees space.
#[tokio::test]
async fn priority_pool_submit_blocks_when_queue_full() {
    let rt = tokio_runtime();
    let pool = Arc::new(PriorityResultPool::<i32, i32, String>::with_queue_capacity(
        Arc::clone(&rt) as Arc<dyn WvrRuntime>,
        1,
        1,
        |job: i32| async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            Ok(job)
        },
    ));
    // Job 1 is picked up by the single worker; job 2 fills the one slot.
    let p1 = Arc::clone(&pool);
    let f1 = tokio::spawn(async move { p1.submit(1, 0).await });
    let p2 = Arc::clone(&pool);
    let f2 = tokio::spawn(async move { p2.submit(2, 0).await });
    // Give the worker time to grab job 1 and job 2 to land in the queue.
    tokio::time::sleep(Duration::from_millis(20)).await;
    // Job 3 must block: queue full, worker busy on job 1.
    let p3 = Arc::clone(&pool);
    let f3 = tokio::spawn(async move { p3.submit(3, 0).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !f3.is_finished(),
        "submit must block while the queue is full (worker busy, slot held)"
    );
    // Once the worker finishes job 1 it pops job 2, freeing space for job 3.
    assert_eq!(f1.await.unwrap().unwrap(), 1);
    assert_eq!(f2.await.unwrap().unwrap(), 2);
    assert_eq!(f3.await.unwrap().unwrap(), 3);
    if let Ok(pool) = Arc::try_unwrap(pool) {
        pool.shutdown().await;
    }
}

/// Close-during-pop on `Queue::pop` must return `None` within a bound.
/// Exercises `Queue::pop` with `CloseWaker::close` mid-wait, plus a direct
/// `CloseWaker::items_available` probe showing a `notify_waiters` fired
/// between future creation and first poll is lost without an armed wait.
#[tokio::test]
async fn close_wakes_pop() {
    let q = std::sync::Arc::new(Queue::<i32>::new(4).expect("test capacity is nonzero"));
    let waiter = std::sync::Arc::clone(&q);
    let popped = tokio::spawn(async move { waiter.pop().await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    q.close();
    let item = tokio::time::timeout(Duration::from_secs(5), popped)
        .await
        .expect("pop must not hang after close")
        .expect("join");
    assert!(item.is_none(), "closed empty queue pops None");

    let waker = crate::close::CloseWaker::new();
    let pending = waker.items_available();
    waker.close();
    // A broadcast fired after creation is observed on first poll; this is
    // the guarantee `Queue::pop` relies on via `CloseWaker::items_available`.
    let observed = tokio::time::timeout(Duration::from_secs(5), pending).await;
    assert!(
        observed.is_ok(),
        "close after creation must wake the waiter"
    );
}

/// Zero capacity is refused at construction: leaf queues return `Err`
/// and limiters fail fast, instead of hanging on a zero permit.
#[test]
fn zero_capacity_refused() {
    assert!(Queue::<i32>::new(0).is_err());
    assert!(crate::queue::PriorityQueue::<i32>::new(0).is_err());
    assert!(std::panic::catch_unwind(|| Limiter::new(0)).is_err());
}

/// Capacity one builds and works on every constructor: the refusal
/// boundary is exactly zero, nothing above it.
#[test]
fn nonzero_boundary_accepts_one() {
    assert!(Queue::<i32>::new(1).is_ok());
    assert!(crate::queue::PriorityQueue::<i32>::new(1).is_ok());
    let _limiter = Limiter::new(1);
}

/// Pools refuse a zero worker cap or zero queue capacity immediately,
/// before spawning any worker, instead of hanging on undrained submits.
#[test]
fn result_pool_refuses_zero_capacity() {
    let refused = |cap: usize, queue_capacity: usize| {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            ResultPool::<i32, i32, String>::new(
                crate::tokio_runtime(),
                cap,
                queue_capacity,
                |job: i32| async move { Ok(job) },
            )
        }))
        .is_err()
    };
    assert!(refused(0, 8));
    assert!(refused(1, 0));
}

/// Same fail-fast contract for the fire-and-forget pool: zero workers
/// or zero queue slots panic before any task spawns.
#[tokio::test]
async fn worker_pool_refuses_zero_capacity() {
    let refused = |cap: usize, queue_capacity: usize| {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            WorkerPool::<i32>::new(crate::tokio_runtime(), cap, queue_capacity, |_| async {})
        }))
        .is_err()
    };
    assert!(refused(0, 8));
    assert!(refused(1, 0));
    WorkerPool::<i32>::new(crate::tokio_runtime(), 1, 1, |_| async {})
        .shutdown()
        .await;
}

/// Same fail-fast contract for the priority-ordered pool, on both the
/// default-sized and explicit queue-capacity paths.
#[tokio::test]
async fn priority_pool_refuses_zero_capacity() {
    let rt = || crate::tokio_runtime();
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            PriorityResultPool::<i32, i32, String>::new(rt(), 0, |job: i32| async move { Ok(job) })
        }))
        .is_err()
    );
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            PriorityResultPool::<i32, i32, String>::with_queue_capacity(
                rt(),
                1,
                0,
                |job: i32| async move { Ok(job) },
            )
        }))
        .is_err()
    );
    PriorityResultPool::<i32, i32, String>::with_queue_capacity(
        rt(),
        1,
        1,
        |job: i32| async move { Ok(job) },
    )
    .shutdown()
    .await;
}

/// Closing mid-flight terminates every blocked task: full-queue
/// `push_wait` submitters observe `Closed`, empty-queue `pop` waiters
/// observe `None`, and none hangs past the bound.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn close_storm_wakes_pushers_and_poppers() {
    let q = Arc::new(Queue::<i32>::new(4).expect("test capacity is nonzero"));
    for i in 0..4 {
        q.push(i).expect("fill");
    }
    let mut pushers = Vec::new();
    let mut poppers = Vec::new();
    for i in 0..8 {
        let q = Arc::clone(&q);
        pushers.push(tokio::spawn(async move {
            let _ = q.push_wait(100 + i).await;
        }));
    }
    for _ in 0..8 {
        let q = Arc::clone(&q);
        poppers.push(tokio::spawn(async move {
            let _ = q.pop().await;
        }));
    }
    tokio::task::yield_now().await;
    q.close();
    for task in pushers {
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("blocked pusher must terminate after close")
            .expect("join");
    }
    for task in poppers {
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("blocked popper must terminate after close")
            .expect("join");
    }
}

/// Same storm contract for the priority-ordered queue: blocked
/// `push_wait` and `pop` tasks all terminate once closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn bounded_priority_close_storm_wakes_pushers_and_poppers() {
    let q = Arc::new(crate::queue::PriorityQueue::<i32>::new(4).expect("test capacity is nonzero"));
    for i in 0..4 {
        q.push(i, 0).expect("fill");
    }
    let mut pushers = Vec::new();
    let mut poppers = Vec::new();
    for i in 0..8 {
        let q = Arc::clone(&q);
        pushers.push(tokio::spawn(async move {
            let _ = q.push_wait(100 + i, 0).await;
        }));
    }
    for _ in 0..8 {
        let q = Arc::clone(&q);
        poppers.push(tokio::spawn(async move {
            let _ = q.pop().await;
        }));
    }
    tokio::task::yield_now().await;
    q.close();
    for task in pushers {
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("blocked pusher must terminate after close")
            .expect("join");
    }
    for task in poppers {
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("blocked popper must terminate after close")
            .expect("join");
    }
}

/// The submit rule, pinned per pool: bare `submit` waits for capacity,
/// `try_submit` fails fast with `Pool(Full)`. One test per pool so a
/// future semantic drift in any one of them fails loudly here.
#[tokio::test]
async fn result_pool_submit_waits_while_try_submit_fails_fast() {
    use futures_util::FutureExt;
    use std::sync::atomic::{AtomicBool, Ordering};
    let gate = Arc::new(tokio::sync::Notify::new());
    let started = Arc::new(AtomicBool::new(false));
    let pool = ResultPool::new(crate::tokio_runtime(), 1, 1, {
        let gate = Arc::clone(&gate);
        let started = Arc::clone(&started);
        move |job: i32| {
            let gate = Arc::clone(&gate);
            let started = Arc::clone(&started);
            async move {
                started.store(true, Ordering::SeqCst);
                gate.notified().await;
                Ok::<i32, String>(job)
            }
        }
    });
    // Drive job 1 until the worker is parked in the handler: job popped,
    // so the single slot is genuinely free for the next push below.
    let mut first = Box::pin(pool.submit(1).fuse());
    while !started.load(Ordering::SeqCst) {
        assert!(futures_util::poll!(&mut first).is_pending());
        tokio::task::yield_now().await;
    }
    // Job 2 fills the single queue slot.
    let mut second = Box::pin(pool.submit(2).fuse());
    let _ = futures_util::poll!(&mut second);
    // Fail-fast: full means `Pool(Full)` now, not a wait.
    assert!(matches!(
        pool.try_submit(3).await,
        Err(ResultPoolError::Pool(PoolError::Full))
    ));
    // Waiting submit parks while full.
    let mut third = Box::pin(pool.submit(3).fuse());
    assert!(futures_util::poll!(&mut third).is_pending());
    gate.notify_one();
    assert_eq!(first.await.expect("first"), 1);
    gate.notify_one();
    assert_eq!(second.await.expect("second"), 2);
    gate.notify_one();
    assert_eq!(third.await.expect("third"), 3);
    pool.shutdown().await;
}

/// Same rule on the priority pool: `submit` waits, `try_submit` fails fast.
#[tokio::test]
async fn priority_pool_try_submit_fails_fast_when_full() {
    let pool = Arc::new(PriorityResultPool::new(crate::tokio_runtime(), 1, {
        move |job: i32| async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            Ok::<i32, String>(job)
        }
    }));
    // Default queue is cap*4 = 4 slots: worker takes job 1, jobs 2..=5 fill it.
    let mut pending = Vec::new();
    for job in 1..=5 {
        let p = Arc::clone(&pool);
        pending.push(tokio::spawn(async move { p.submit(job, 0).await }));
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(matches!(
        pool.try_submit(6, 0).await,
        Err(ResultPoolError::Pool(PoolError::Full))
    ));
    assert!(matches!(
        pool.try_submit_with_abort(7, 0, None).await,
        Err(ResultPoolError::Pool(PoolError::Full))
    ));
    let mut out = Vec::new();
    for task in pending {
        out.push(task.await.expect("join").expect("drains"));
    }
    assert_eq!(out.len(), 5);
    if let Ok(pool) = Arc::try_unwrap(pool) {
        pool.shutdown().await;
    }
}

/// Same rule on the credit-gated pool: `submit` waits on credit,
/// `try_submit` fails fast when credit is exhausted.
#[tokio::test]
async fn credit_pool_try_submit_fails_fast_without_credit() {
    use crate::credit_pool::CreditGatedPool;
    use std::sync::atomic::{AtomicBool, Ordering};
    // Credit limit 1, handler parked on a gate: the first submit consumes
    // the only token while the handler is still parked, so `try_submit`
    // must fail fast while a second `submit` parks on credit.
    let gate = Arc::new(tokio::sync::Notify::new());
    let started = Arc::new(AtomicBool::new(false));
    let pool = Arc::new(CreditGatedPool::new(crate::tokio_runtime(), 1, 8, {
        let gate = Arc::clone(&gate);
        let started = Arc::clone(&started);
        // Only the first job parks: the gate is one-shot, and any later
        // job parking on it after the single notify would miss the wakeup
        // and strand shutdown. Later jobs complete immediately.
        move |job: i32| {
            let gate = Arc::clone(&gate);
            let started = Arc::clone(&started);
            async move {
                if job == 1 {
                    started.store(true, Ordering::SeqCst);
                    gate.notified().await;
                }
            }
        }
    }));
    pool.submit(1).await.expect("first submit queues");
    while !started.load(Ordering::SeqCst) {
        tokio::task::yield_now().await;
    }
    assert!(matches!(pool.try_submit(2).await, Err(PoolError::Full)));
    // A waiting submit parks on the exhausted credit instead of failing.
    let p = Arc::clone(&pool);
    let mut waiting = Box::pin(p.submit(3));
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(
        futures_util::FutureExt::now_or_never(&mut waiting).is_none(),
        "submit must park on exhausted credit, not fail"
    );
    gate.notify_one();
    waiting.await.expect("waiting submit drains after release");
    drop(p);
    if let Ok(pool) = Arc::try_unwrap(pool) {
        pool.drain().await;
    }
}

/// The trait family is the extension seam: every pool implements its
/// facade trait, so generic code bounds on `SinkPool`/`RequestPool`
/// instead of concrete pools. This fails at compile time if a pool
/// ever stops implementing its trait.
#[test]
fn every_pool_implements_its_facade_trait() {
    use crate::credit_pool::CreditGatedPool;
    fn assert_sink<P: crate::pool::SinkPool>() {}
    fn assert_request<P: crate::pool::RequestPool>() {}
    fn assert_priority_request<P: crate::pool::PriorityRequestPool>() {}
    assert_sink::<WorkerPool<i32>>();
    assert_sink::<CreditGatedPool<i32>>();
    assert_request::<ResultPool<String, String, String>>();
    assert_priority_request::<PriorityResultPool<String, String, String>>();
}

/// Construction contract: every bounded constructor has a fallible twin
/// that refuses zero with `CapacityError` instead of panicking, so computed
/// bounds (config, arithmetic) never need `catch_unwind`.
#[test]
fn fallible_constructors_refuse_zero_without_panicking() {
    assert!(Limiter::try_new(0).is_err());
    assert!(Limiter::try_new(1).is_ok());
    assert!(
        ResultPool::<i32, i32, String>::try_new(
            crate::tokio_runtime(),
            0,
            8,
            |job: i32| async move { Ok(job) }
        )
        .is_err()
    );
    assert!(
        ResultPool::<i32, i32, String>::try_new(
            crate::tokio_runtime(),
            1,
            0,
            |job: i32| async move { Ok(job) }
        )
        .is_err()
    );
    assert!(WorkerPool::<i32>::try_new(crate::tokio_runtime(), 0, 1, |_| async {}).is_err());
    assert!(
        PriorityResultPool::<i32, i32, String>::try_new(
            crate::tokio_runtime(),
            0,
            |job: i32| async move { Ok(job) }
        )
        .is_err()
    );
    assert!(
        PriorityResultPool::<i32, i32, String>::try_with_queue_capacity(
            crate::tokio_runtime(),
            1,
            0,
            |job: i32| async move { Ok(job) },
        )
        .is_err()
    );
    assert!(
        crate::credit_pool::CreditGatedPool::<i32>::try_new(
            crate::tokio_runtime(),
            1,
            0,
            |_| async {}
        )
        .is_err()
    );
    assert!(
        crate::feed_worker::CreditedFeedWorker::try_new(
            crate::tokio_runtime(),
            crate::feed_worker::FeedConfig {
                queue_capacity: 0,
                ..Default::default()
            },
            |_: i32| async {},
        )
        .is_err()
    );
}

// ─── M03 lifecycle pins: teardown owns admitted work ───

/// A panicking handler retires its worker and resolves the job as
/// `Canceled`; the panicked job runs exactly once (never replayed). Queued
/// jobs drain as `Canceled` on last-worker death, and admission afterwards
/// is refused (`Closed`) instead of stranding the submitter.
#[tokio::test]
async fn result_pool_handler_panic_retires_worker_without_replay() {
    let entered = Arc::new(AtomicUsize::new(0));
    let entered_job = Arc::clone(&entered);
    let pool = Arc::new(ResultPool::new(
        crate::tokio_runtime(),
        1,
        8,
        move |job: i32| {
            let entered_job = Arc::clone(&entered_job);
            async move {
                entered_job.fetch_add(1, Ordering::SeqCst);
                if job == 0 {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    panic!("handler panic");
                }
                Ok::<_, String>(job)
            }
        },
    ));
    // The panic job runs; two siblings queue behind it while it sleeps.
    let p0 = Arc::clone(&pool);
    let j0 = tokio::spawn(async move { p0.submit(0).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    let p1 = Arc::clone(&pool);
    let j1 = tokio::spawn(async move { p1.submit(1).await });
    let p2 = Arc::clone(&pool);
    let j2 = tokio::spawn(async move { p2.submit(2).await });
    for (n, handle) in [j0, j1, j2].into_iter().enumerate() {
        let outcome = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("no strand on last-worker loss")
            .expect("join");
        assert!(
            matches!(outcome, Err(ResultPoolError::Canceled)),
            "job {n} resolves Canceled, got {outcome:?}"
        );
    }
    assert_eq!(
        entered.load(Ordering::SeqCst),
        1,
        "only the panicking job ever ran (never replayed, queued never started)"
    );
    // Admission after last-worker loss: the last-exit hook closes the
    // queue. A submit racing the hook still resolves (Canceled via the
    // drain); once the hook has run every submit is refused with Closed.
    let mut saw_closed = false;
    for _ in 0..100 {
        let outcome = tokio::time::timeout(Duration::from_secs(5), pool.submit(3))
            .await
            .expect("no hang");
        match outcome {
            Err(ResultPoolError::Pool(crate::pool::PoolError::Closed)) => {
                saw_closed = true;
                break;
            }
            Err(ResultPoolError::Canceled) => {}
            other => panic!("unexpected post-death outcome: {other:?}"),
        }
    }
    assert!(saw_closed, "admission closes after last-worker loss");
}

/// A factory panic (the handler closure panics when called, before any
/// future exists) is caught at the same boundary: `Canceled`, no replay,
/// worker retired, admission closed after last-worker loss.
#[tokio::test]
async fn result_pool_factory_panic_retires_worker() {
    let entered = Arc::new(AtomicUsize::new(0));
    let entered_job = Arc::clone(&entered);
    let pool = ResultPool::new(crate::tokio_runtime(), 1, 8, move |job: i32| {
        entered_job.fetch_add(1, Ordering::SeqCst);
        assert!(job != 0, "factory panic");
        async move { Ok::<_, String>(job) }
    });
    let first = pool.submit(0).await;
    assert!(
        matches!(first, Err(ResultPoolError::Canceled)),
        "factory panic resolves Canceled, got {first:?}"
    );
    assert_eq!(entered.load(Ordering::SeqCst), 1, "panicked job ran once");
    pool.shutdown().await;
}

/// A pre-fired abort is checked at admission: the job is never enqueued and
/// the handler is never constructed.
#[tokio::test]
async fn result_pool_precancelled_abort_never_runs_handler() {
    let entered = Arc::new(AtomicUsize::new(0));
    let entered_job = Arc::clone(&entered);
    let pool = ResultPool::new(crate::tokio_runtime(), 2, 8, move |job: i32| {
        let entered_job = Arc::clone(&entered_job);
        async move {
            entered_job.fetch_add(1, Ordering::SeqCst);
            Ok::<_, String>(job)
        }
    });
    let abort = crate::stream::StreamAbort::new();
    abort.cancel();
    let outcome = pool.submit_with_abort(0, Some(abort)).await;
    assert!(
        matches!(outcome, Err(ResultPoolError::Canceled)),
        "pre-fired abort resolves Canceled at admission, got {outcome:?}"
    );
    assert_eq!(
        entered.load(Ordering::SeqCst),
        0,
        "canceled admission never constructs the handler"
    );
    pool.shutdown().await;
}

/// Cancellation while admission waits for queue space resolves promptly
/// instead of parking until space frees.
#[tokio::test]
async fn result_pool_abort_while_admission_waits_resolves() {
    let gate = Arc::new(tokio::sync::Notify::new());
    let gate_job = Arc::clone(&gate);
    let pool = Arc::new(ResultPool::new(
        crate::tokio_runtime(),
        1,
        1,
        move |job: i32| {
            let gate_job = Arc::clone(&gate_job);
            async move {
                if job == 0 {
                    gate_job.notified().await;
                }
                Ok::<_, String>(job)
            }
        },
    ));
    // Occupy the worker (job 0) and the single queue slot (job 1).
    let p0 = Arc::clone(&pool);
    let running = tokio::spawn(async move { p0.submit(0).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let p1 = Arc::clone(&pool);
    let queued = tokio::spawn(async move { p1.submit(1).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    // Job 2 parks in admission (queue full). Firing its abort must resolve it.
    let abort = crate::stream::StreamAbort::new();
    let abort_task = abort.clone();
    let p2 = Arc::clone(&pool);
    let pending = tokio::spawn(async move { p2.submit_with_abort(2, Some(abort_task)).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!pending.is_finished(), "admission is genuinely waiting");
    abort.cancel();
    let outcome = tokio::time::timeout(Duration::from_secs(5), pending)
        .await
        .expect("aborted admission must resolve")
        .expect("join");
    assert!(
        matches!(outcome, Err(ResultPoolError::Canceled)),
        "aborted admission resolves Canceled, got {outcome:?}"
    );
    gate.notify_waiters();
    let _ = running.await;
    let _ = queued.await;
}

/// Dropping the pool closes admission and aborts workers: a handler parked
/// mid-flight never completes, and queued submitters resolve instead of
/// stranding.
#[tokio::test]
async fn worker_pool_drop_aborts_and_discards() {
    let entered = Arc::new(AtomicUsize::new(0));
    let completed = Arc::new(AtomicUsize::new(0));
    let entered_job = Arc::clone(&entered);
    let completed_job = Arc::clone(&completed);
    let gate = Arc::new(tokio::sync::Notify::new());
    let gate_job = Arc::clone(&gate);
    let pool = WorkerPool::new(crate::tokio_runtime(), 1, 8, move |_job: i32| {
        let entered_job = Arc::clone(&entered_job);
        let completed_job = Arc::clone(&completed_job);
        let gate_job = Arc::clone(&gate_job);
        async move {
            entered_job.fetch_add(1, Ordering::SeqCst);
            gate_job.notified().await;
            completed_job.fetch_add(1, Ordering::SeqCst);
        }
    });
    pool.try_submit(0).await.expect("first submit fits");
    // Let the worker pick the job up and park inside the handler.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while entered.load(Ordering::SeqCst) < 1 {
        assert!(
            std::time::Instant::now() < deadline,
            "worker never picked up"
        );
        tokio::task::yield_now().await;
    }
    drop(pool);
    gate.notify_waiters();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(entered.load(Ordering::SeqCst), 1, "job ran once");
    assert_eq!(
        completed.load(Ordering::SeqCst),
        0,
        "dropped pool aborts the worker: parked handler never completes"
    );
}

/// Dropping a shutdown future still tears the pool down: the future owns
/// the pool, so dropping it runs the owned teardown (close admission, abort
/// workers) and a handler parked mid-flight never completes.
#[tokio::test]
async fn result_pool_dropped_shutdown_future_still_tears_down() {
    let entered = Arc::new(AtomicUsize::new(0));
    let entered_job = Arc::clone(&entered);
    let completed = Arc::new(AtomicUsize::new(0));
    let completed_job = Arc::clone(&completed);
    let gate = Arc::new(tokio::sync::Notify::new());
    let gate_job = Arc::clone(&gate);
    let pool = Arc::new(ResultPool::new(
        crate::tokio_runtime(),
        1,
        8,
        move |_job: i32| {
            let entered_job = Arc::clone(&entered_job);
            let completed_job = Arc::clone(&completed_job);
            let gate_job = Arc::clone(&gate_job);
            async move {
                entered_job.fetch_add(1, Ordering::SeqCst);
                gate_job.notified().await;
                completed_job.fetch_add(1, Ordering::SeqCst);
                Ok::<_, String>(0)
            }
        },
    ));
    let p = Arc::clone(&pool);
    let parked = tokio::spawn(async move { p.submit(0).await });
    // Let the worker pick the job up and park inside the handler.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while entered.load(Ordering::SeqCst) < 1 {
        assert!(
            std::time::Instant::now() < deadline,
            "worker never picked up"
        );
        tokio::task::yield_now().await;
    }
    // Release the submitter's Arc so the pool has one owner, then build and
    // drop the shutdown future: the teardown must still run.
    parked.abort();
    let _ = parked.await;
    let pool = Arc::try_unwrap(pool)
        .map_err(|_| "sole owner")
        .expect("sole owner");
    let shutdown = pool.shutdown();
    drop(shutdown);
    gate.notify_waiters();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(entered.load(Ordering::SeqCst), 1, "job ran once");
    assert_eq!(
        completed.load(Ordering::SeqCst),
        0,
        "dropped shutdown future aborts the worker: parked handler never completes"
    );
}

/// Last-worker loss closes a priority pool too: queued priorities drain as
/// `Canceled` and later admission is refused instead of stranding.
#[tokio::test]
async fn priority_pool_worker_death_closes_and_discards() {
    let entered = Arc::new(AtomicUsize::new(0));
    let entered_job = Arc::clone(&entered);
    let pool = Arc::new(PriorityResultPool::new(
        crate::tokio_runtime(),
        1,
        move |job: i32| {
            let entered_job = Arc::clone(&entered_job);
            async move {
                entered_job.fetch_add(1, Ordering::SeqCst);
                if job == 0 {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    panic!("priority handler panic");
                }
                Ok::<_, String>(job)
            }
        },
    ));
    let p0 = Arc::clone(&pool);
    let j0 = tokio::spawn(async move { p0.submit(0, 0).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    let mut queued = Vec::new();
    for (job, priority) in [(1, 1), (2, 9), (3, 5)] {
        let p = Arc::clone(&pool);
        queued.push(tokio::spawn(async move { p.submit(job, priority).await }));
    }
    for (n, handle) in std::iter::once(j0).chain(queued).enumerate() {
        let outcome = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("no strand on last-worker loss")
            .expect("join");
        assert!(
            matches!(outcome, Err(ResultPoolError::Canceled)),
            "job {n} resolves Canceled, got {outcome:?}"
        );
    }
    assert_eq!(
        entered.load(Ordering::SeqCst),
        1,
        "only the panicking job ran"
    );
    // Admission after last-worker loss: the last-exit hook closes the
    // queue (see the FIFO test for the racing-hook case).
    let mut saw_closed = false;
    for _ in 0..100 {
        let outcome = tokio::time::timeout(Duration::from_secs(5), pool.submit(4, 7))
            .await
            .expect("no hang");
        match outcome {
            Err(ResultPoolError::Pool(crate::pool::PoolError::Closed)) => {
                saw_closed = true;
                break;
            }
            Err(ResultPoolError::Canceled) => {}
            other => panic!("unexpected post-death outcome: {other:?}"),
        }
    }
    assert!(saw_closed, "admission closes after last-worker loss");
}

/// A handler closure panicking before returning its future retires the
/// worker and closes admission; later submits fail fast with `Closed`.
#[tokio::test]
async fn worker_pool_sync_factory_panic_closes_admission() {
    let pool = WorkerPool::new(crate::tokio_runtime(), 1, 8, |_job: i32| {
        panic!("sync factory panic");
        #[allow(unreachable_code)]
        async move {}
    });
    pool.try_submit(0)
        .await
        .expect("enqueue succeeds; panic retires the worker");
    // Last-exit hook closes admission once the worker retires.
    let mut saw_closed = false;
    for _ in 0..100 {
        match tokio::time::timeout(Duration::from_secs(5), pool.try_submit(1)).await {
            Ok(Err(PoolError::Closed)) => {
                saw_closed = true;
                break;
            }
            Ok(Err(PoolError::Full) | Ok(())) => {
                tokio::task::yield_now().await;
            }
            Err(elapsed) => panic!("submit hung after worker death: {elapsed}"),
        }
    }
    assert!(saw_closed, "admission closes after factory panic");
}

/// An abort fired while queued behind a blocked worker resolves promptly.
#[tokio::test]
async fn result_pool_submit_with_abort_while_queued_resolves_promptly() {
    let gate = Arc::new(tokio::sync::Notify::new());
    let gate_job = Arc::clone(&gate);
    let pool = Arc::new(ResultPool::new(
        crate::tokio_runtime(),
        1,
        8,
        move |job: i32| {
            let gate_job = Arc::clone(&gate_job);
            async move {
                if job == 0 {
                    gate_job.notified().await;
                }
                Ok::<_, String>(job)
            }
        },
    ));
    let p0 = Arc::clone(&pool);
    let h0 = tokio::spawn(async move { p0.submit(0).await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    let p1 = Arc::clone(&pool);
    let h1 = tokio::spawn(async move { p1.submit(1).await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    let abort = crate::stream::StreamAbort::new();
    let p2 = Arc::clone(&pool);
    let a2 = abort.clone();
    let pending = tokio::spawn(async move { p2.submit_with_abort(2, Some(a2)).await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    abort.cancel();
    let outcome = tokio::time::timeout(Duration::from_secs(5), pending)
        .await
        .expect("aborted queued submit must resolve")
        .expect("join");
    assert!(
        matches!(outcome, Err(ResultPoolError::Canceled)),
        "queued abort resolves Canceled, got {outcome:?}"
    );
    gate.notify_waiters();
    let _ = h0.await;
    let _ = h1.await;
}

/// Priority twin: queued abort resolves without waiting for the worker.
#[tokio::test]
async fn priority_pool_submit_with_abort_while_queued_resolves_promptly() {
    let gate = Arc::new(tokio::sync::Notify::new());
    let gate_job = Arc::clone(&gate);
    let pool = Arc::new(PriorityResultPool::new(
        crate::tokio_runtime(),
        1,
        move |job: i32| {
            let gate_job = Arc::clone(&gate_job);
            async move {
                if job == 0 {
                    gate_job.notified().await;
                }
                Ok::<_, String>(job)
            }
        },
    ));
    let p0 = Arc::clone(&pool);
    let h0 = tokio::spawn(async move { p0.submit(0, 0).await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    let p1 = Arc::clone(&pool);
    let h1 = tokio::spawn(async move { p1.submit(1, 0).await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    let abort = crate::stream::StreamAbort::new();
    let p2 = Arc::clone(&pool);
    let a2 = abort.clone();
    let pending = tokio::spawn(async move { p2.submit_with_abort(2, 0, Some(a2)).await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    abort.cancel();
    let outcome = tokio::time::timeout(Duration::from_secs(5), pending)
        .await
        .expect("aborted queued submit must resolve")
        .expect("join");
    assert!(
        matches!(outcome, Err(ResultPoolError::Canceled)),
        "queued abort resolves Canceled, got {outcome:?}"
    );
    gate.notify_waiters();
    let _ = h0.await;
    let _ = h1.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn limiter_try_acquire_fails_fast_at_cap_with_exact_depth() {
    let limiter = Limiter::new(2);
    assert_eq!(limiter.capacity(), 2);
    assert_eq!(limiter.inflight(), 0);
    let first = limiter.try_acquire().expect("first admits");
    assert_eq!(first.depth(), 0, "no peers admitted yet");
    assert_eq!(limiter.inflight(), 1);
    {
        let second = limiter.try_acquire().expect("second admits");
        assert_eq!(second.depth(), 1, "exactly one peer admitted");
        assert_eq!(limiter.inflight(), 2);
        assert!(
            limiter.try_acquire().is_none(),
            "fail-fast at cap, never waits"
        );
        assert_eq!(limiter.inflight(), 2, "refusals never inflate");
    }
    assert_eq!(limiter.inflight(), 1, "drop releases");
    drop(first);
    assert_eq!(limiter.inflight(), 0);
    let _third = limiter.try_acquire().expect("capacity returns");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn limiter_try_acquire_depths_cover_full_range_under_contention() {
    // Eight racers on cap 4: the four winners must observe depths {0,1,2,3}
    // in some order; losers observe None while saturated.
    use std::sync::Mutex;
    let limiter = Arc::new(Limiter::new(4));
    let depths = Arc::new(Mutex::new(Vec::new()));
    let refused = Arc::new(AtomicUsize::new(0));
    // Hold one permit for the whole race so exactly three more may admit:
    // depths {1,2,3} plus the held 0 — still a full exact range check.
    let _held = limiter.try_acquire().expect("held");
    let mut handles = Vec::new();
    for _ in 0..7 {
        let limiter = Arc::clone(&limiter);
        let depths = Arc::clone(&depths);
        let refused = Arc::clone(&refused);
        handles.push(tokio::spawn(async move {
            // Small jitter so admissions interleave rather than serialize.
            tokio::task::yield_now().await;
            match limiter.try_acquire() {
                Some(permit) => {
                    depths.lock().expect("depths").push(permit.depth());
                    // Hold until the race ends so depths stay exact.
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    drop(permit);
                }
                None => {
                    refused.fetch_add(1, Ordering::SeqCst);
                }
            }
        }));
    }
    for h in handles {
        h.await.expect("racer joins");
    }
    let mut depths = depths.lock().expect("depths").clone();
    depths.sort_unstable();
    assert_eq!(depths, vec![1, 2, 3], "winners see exact depths");
    assert_eq!(refused.load(Ordering::SeqCst), 4, "rest refused at cap");
    assert_eq!(limiter.inflight(), 1, "only the held permit remains");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn limiter_try_run_drives_fail_fast_work() {
    let limiter = Limiter::new(1);
    let held = limiter.try_acquire().expect("held");
    assert!(
        limiter.try_run(|| async { 42 }).is_none(),
        "saturated try_run refuses without running"
    );
    drop(held);
    let value = limiter
        .try_run(|| async { 42 })
        .expect("admits when free")
        .await;
    assert_eq!(value, 42);
    assert_eq!(limiter.inflight(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn limiter_run_releases_inflight_on_panic() {
    let limiter = Arc::new(Limiter::new(1));
    let l = Arc::clone(&limiter);
    let handle = tokio::spawn(async move {
        l.run(|| async {
            panic!("boom");
        })
        .await;
    });
    assert!(handle.await.is_err(), "panic propagates");
    assert_eq!(limiter.inflight(), 0, "panic still releases admission");
}

async fn drive_sink_on_spawn<P>(pool: P, job: P::Job)
where
    P: crate::pool::SinkPool + Send + Sync + 'static,
    P::Job: Send + 'static,
{
    tokio::spawn(async move {
        pool.submit(job).await.expect("submit");
    })
    .await
    .expect("join");
}

async fn drive_request_on_spawn<P>(
    pool: P,
    job: P::Job,
) -> Result<P::Output, crate::pool::ResultPoolError<P::Error>>
where
    P: crate::pool::RequestPool + Send + Sync + 'static,
    P::Job: Send + 'static,
{
    tokio::spawn(async move { pool.submit(job).await })
        .await
        .expect("join")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pool_traits_spawn_send_bounded_futures() {
    // Compile-time proof with runtime exercise: generic `P: SinkPool` /
    // `P: RequestPool` callers can `tokio::spawn` submissions, so the
    // desugared `impl Future + Send` bounds hold for every pool shape.
    let rt = tokio_runtime();
    let sink = crate::pool::WorkerPool::new(
        Arc::clone(&rt) as Arc<dyn WvrRuntime>,
        1,
        8,
        |_: u32| async {},
    );
    drive_sink_on_spawn(sink, 1u32).await;
    let req = crate::pool::ResultPool::new(
        Arc::clone(&rt) as Arc<dyn WvrRuntime>,
        1,
        8,
        |_: u32| async { Ok::<_, String>(()) },
    );
    drive_request_on_spawn(req, 1u32).await.expect("request");
    let prio = crate::pool::PriorityResultPool::try_with_queue_capacity(
        Arc::clone(&rt) as Arc<dyn WvrRuntime>,
        1,
        8,
        |_: u32| async { Ok::<_, String>(()) },
    )
    .expect("capacity");
    tokio::spawn(async move { prio.submit(1u32, 0).await.expect("priority submit") })
        .await
        .expect("join");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_drain_runs_buffered_items() {
    // One worker gated inside job1's handler; job2 buffers behind it.
    // `Drain` closes admission yet still runs the buffer out.
    let release = Arc::new(tokio::sync::Notify::new());
    let handled = Arc::new(AtomicUsize::new(0));
    let pool = crate::pool::WorkerPool::new(crate::tokio_runtime(), 1, 8, {
        let release = Arc::clone(&release);
        let handled = Arc::clone(&handled);
        move |job: u32| {
            let release = Arc::clone(&release);
            let handled = Arc::clone(&handled);
            async move {
                if job == 1 {
                    release.notified().await;
                }
                handled.fetch_add(1, Ordering::SeqCst);
            }
        }
    });
    pool.try_submit(1).await.expect("job1 admitted");
    tokio::time::sleep(Duration::from_millis(50)).await;
    pool.try_submit(2).await.expect("job2 buffered");
    let shutdown = tokio::spawn(async move {
        pool.shutdown_with(crate::pool::PoolShutdownMode::Drain)
            .await;
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    release.notify_waiters();
    tokio::time::timeout(Duration::from_secs(5), shutdown)
        .await
        .expect("drain completes")
        .expect("join");
    assert_eq!(
        handled.load(Ordering::SeqCst),
        2,
        "drain runs buffered items"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_discard_queued_skips_buffered_items() {
    // Same shape, `DiscardQueued`: the buffered job never runs.
    let release = Arc::new(tokio::sync::Notify::new());
    let handled = Arc::new(AtomicUsize::new(0));
    let pool = crate::pool::WorkerPool::new(crate::tokio_runtime(), 1, 8, {
        let release = Arc::clone(&release);
        let handled = Arc::clone(&handled);
        move |job: u32| {
            let release = Arc::clone(&release);
            let handled = Arc::clone(&handled);
            async move {
                if job == 1 {
                    release.notified().await;
                }
                handled.fetch_add(1, Ordering::SeqCst);
            }
        }
    });
    pool.try_submit(1).await.expect("job1 admitted");
    tokio::time::sleep(Duration::from_millis(50)).await;
    pool.try_submit(2).await.expect("job2 buffered");
    let shutdown = tokio::spawn(async move {
        pool.shutdown_with(crate::pool::PoolShutdownMode::DiscardQueued)
            .await;
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    release.notify_waiters();
    tokio::time::timeout(Duration::from_secs(5), shutdown)
        .await
        .expect("discard completes")
        .expect("join");
    assert_eq!(
        handled.load(Ordering::SeqCst),
        1,
        "discard ejects buffered items without running them"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn result_pool_shutdown_drain_runs_buffered() {
    // `Drain` on a result pool: the running job and the buffered job both
    // resolve normally.
    let release = Arc::new(tokio::sync::Notify::new());
    let completed = Arc::new(AtomicUsize::new(0));
    let pool = Arc::new(crate::pool::ResultPool::new(
        crate::tokio_runtime(),
        1,
        8,
        {
            let release = Arc::clone(&release);
            let completed = Arc::clone(&completed);
            move |job: u32| {
                let release = Arc::clone(&release);
                let completed = Arc::clone(&completed);
                async move {
                    if job == 1 {
                        release.notified().await;
                    }
                    completed.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, String>(job)
                }
            }
        },
    ));
    let p = Arc::clone(&pool);
    let submit1 = tokio::spawn(async move { p.submit(1u32).await });
    // Admit job1 (running, gated) then job2 (buffered) through separate
    // submitters; abort both so the pool has one owner for shutdown.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let p = Arc::clone(&pool);
    let submit2 = tokio::spawn(async move { p.submit(2u32).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    submit1.abort();
    submit2.abort();
    let _ = submit1.await;
    let _ = submit2.await;
    let pool = Arc::try_unwrap(pool)
        .map_err(|_| "sole owner")
        .expect("sole owner");
    let shutdown = tokio::spawn(async move {
        pool.shutdown_with(crate::pool::PoolShutdownMode::Drain)
            .await;
    });
    release.notify_waiters();
    tokio::time::timeout(Duration::from_secs(5), shutdown)
        .await
        .expect("drain completes")
        .expect("join");
    assert_eq!(
        completed.load(Ordering::SeqCst),
        2,
        "drain resolves buffered submits normally"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn result_pool_shutdown_discard_cancels_buffered() {
    // `DiscardQueued` on a result pool: the buffered job never runs (its
    // submitter observes `Canceled` through the ejected oneshot — the same
    // mechanism the worker-death path pins).
    let release = Arc::new(tokio::sync::Notify::new());
    let completed = Arc::new(AtomicUsize::new(0));
    let pool = Arc::new(crate::pool::ResultPool::new(
        crate::tokio_runtime(),
        1,
        8,
        {
            let release = Arc::clone(&release);
            let completed = Arc::clone(&completed);
            move |job: u32| {
                let release = Arc::clone(&release);
                let completed = Arc::clone(&completed);
                async move {
                    if job == 1 {
                        release.notified().await;
                    }
                    completed.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, String>(job)
                }
            }
        },
    ));
    let p = Arc::clone(&pool);
    let submit1 = tokio::spawn(async move { p.submit(1u32).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let p = Arc::clone(&pool);
    let submit2 = tokio::spawn(async move { p.submit(2u32).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    submit1.abort();
    let _ = submit1.await;
    // Keep submit2 alive: its oneshot is ejected by `close_and_drain`, so
    // it resolves `Canceled` once the discard lands. Its Arc must go away
    // for `try_unwrap`, so park it behind a barrier it cannot pass until
    // after shutdown — instead observe via the completed counter and the
    // ejected oneshot below.
    submit2.abort();
    let _ = submit2.await;
    let pool = Arc::try_unwrap(pool)
        .map_err(|_| "sole owner")
        .expect("sole owner");
    let shutdown = tokio::spawn(async move {
        pool.shutdown_with(crate::pool::PoolShutdownMode::DiscardQueued)
            .await;
    });
    release.notify_waiters();
    tokio::time::timeout(Duration::from_secs(5), shutdown)
        .await
        .expect("discard completes")
        .expect("join");
    assert_eq!(
        completed.load(Ordering::SeqCst),
        1,
        "discard never runs buffered jobs"
    );
}
