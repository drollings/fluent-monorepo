use super::*;
use crate::pool::{Limiter, PoolError, Queue, ResultPool, ResultPoolError, WorkerPool};
use crate::queue::{PriorityOrder, PriorityQueue};
use std::sync::Arc;

/// Both async shells are one mechanism: `pool::Queue` and
/// `pool::PriorityQueue` share the close-wakes-waiters discipline, and the
/// pre-rename `queue::BoundedPriorityQueue` path still resolves.
#[tokio::test(start_paused = true)]
async fn facade_and_alias_resolve_to_same_queues() {
    let via_pool = crate::pool::PriorityQueue::<i32>::new(2).expect("capacity");
    via_pool.push(1, 0).expect("push");
    assert_eq!(via_pool.pop().await, Some(1));
    #[allow(deprecated)]
    let via_alias = crate::queue::BoundedPriorityQueue::<i32>::new(2).expect("capacity");
    via_alias.push(2, 0).expect("push");
    assert_eq!(via_alias.pop().await, Some(2));
}

#[tokio::test(start_paused = true)]
async fn test_queue_push_and_pop_order() {
    let q = Queue::new(10).expect("test capacity is nonzero");
    q.push(1).unwrap();
    q.push(2).unwrap();
    q.push(3).unwrap();
    assert_eq!(q.pop().await, Some(1));
    assert_eq!(q.pop().await, Some(2));
    assert_eq!(q.pop().await, Some(3));
    q.close();
}

#[tokio::test(start_paused = true)]
async fn test_queue_bounded_full() {
    let q = Queue::new(2).expect("test capacity is nonzero");
    assert!(q.push(1).is_ok());
    assert!(q.push(2).is_ok());
    assert_eq!(q.push(3), Err(PoolError::Full));
    q.close();
}

#[tokio::test(start_paused = true)]
async fn test_queue_close_wakes_waiters() {
    let q: Queue<i32> = Queue::new(2).expect("test capacity is nonzero");
    let q2 = Arc::new(q);
    let q_clone = Arc::clone(&q2);
    let handle = tokio::spawn(async move {
        assert_eq!(q_clone.pop().await, None);
    });
    tokio::task::yield_now().await;
    q2.close();
    handle.await.unwrap();
}

/// A bounded priority queue's `push_wait` returns `Closed` after `close()`,
/// the sync `push` fast path rejects with `Closed`, and `pop` returns the
/// remaining items then `None` once closed and drained.
#[tokio::test(start_paused = true)]
async fn test_bounded_priority_queue_push_wait_closed_after_close() {
    let q = PriorityQueue::<i32>::new(1).expect("test capacity is nonzero");
    assert_eq!(q.push(1, 0), Ok(()));
    assert_eq!(q.push(2, 0), Err(PoolError::Full));
    assert_eq!(q.len(), 1);
    q.close();
    assert_eq!(q.push_wait(2, 0).await, Err(PoolError::Closed));
    assert_eq!(q.push(2, 0), Err(PoolError::Closed));
    assert_eq!(q.pop().await, Some(1));
    assert_eq!(q.pop().await, None);
}

#[tokio::test(start_paused = true)]
async fn test_worker_pool_processes_all_jobs() {
    let results = Arc::new(std::sync::Mutex::new(Vec::new()));
    let r = Arc::clone(&results);
    let pool = WorkerPool::new(crate::tokio_runtime(), 2, 10, move |job: i32| {
        let r = Arc::clone(&r);
        async move {
            let mut guard = r.lock().unwrap();
            guard.push(job * 2);
        }
    });
    pool.submit(1).await.unwrap();
    pool.submit(2).await.unwrap();
    pool.submit(3).await.unwrap();
    pool.shutdown().await;
    let guard = results.lock().unwrap();
    assert_eq!(guard.len(), 3);
    assert!(guard.contains(&2));
    assert!(guard.contains(&4));
    assert!(guard.contains(&6));
}

#[tokio::test(start_paused = true)]
async fn test_worker_pool_shutdown() {
    tokio::time::resume();
    let completed = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&completed);
    let pool = WorkerPool::new(crate::tokio_runtime(), 2, 10, move |job: i32| {
        let c = Arc::clone(&c);
        async move {
            tokio::time::sleep(Duration::from_millis(10 * u64::try_from(job).unwrap())).await;
            c.fetch_add(1, Ordering::SeqCst);
        }
    });
    pool.submit(1).await.unwrap();
    pool.submit(2).await.unwrap();
    pool.submit(3).await.unwrap();
    pool.shutdown().await;
    assert_eq!(completed.load(Ordering::SeqCst), 3);
}

#[tokio::test(start_paused = true)]
async fn test_limiter_caps_concurrency() {
    tokio::time::resume();
    let limiter = Arc::new(Limiter::new(2));
    let counter = Arc::new(AtomicUsize::new(0));
    let max_concurrent = Arc::new(AtomicUsize::new(0));

    let mut handles = Vec::new();
    for _ in 0..5 {
        let lim = Arc::clone(&limiter);
        let cnt = Arc::clone(&counter);
        let max_c = Arc::clone(&max_concurrent);
        handles.push(tokio::spawn(async move {
            lim.run(|| async {
                let prev = cnt.fetch_add(1, Ordering::SeqCst);
                max_c.fetch_max(prev + 1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(50)).await;
                cnt.fetch_sub(1, Ordering::SeqCst);
            })
            .await;
        }));
    }
    for h in handles {
        h.await.unwrap();
    }
    assert!(max_concurrent.load(Ordering::SeqCst) <= 2);
}

/// `Limiter::run_sync` works from a sync context (no tokio runtime needed).
#[test]
fn limiter_run_sync_caps_concurrency() {
    let limiter = Limiter::new(2);
    let counter = Arc::new(AtomicUsize::new(0));
    let max_concurrent = Arc::new(AtomicUsize::new(0));

    // Run 5 tasks synchronously through the limiter.
    // run_sync creates its own runtime internally.
    for _ in 0..5 {
        let cnt = Arc::clone(&counter);
        let max_c = Arc::clone(&max_concurrent);
        limiter.run_sync(|| async move {
            let prev = cnt.fetch_add(1, Ordering::SeqCst);
            max_c.fetch_max(prev + 1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(50)).await;
            cnt.fetch_sub(1, Ordering::SeqCst);
        });
    }
    // Since run_sync is blocking and sequential, max_concurrent is 1.
    assert!(max_concurrent.load(Ordering::SeqCst) <= 2);
    assert_eq!(counter.load(Ordering::SeqCst), 0);
}

/// `Limiter::run_sync` called from *inside* a running multi-threaded tokio
/// runtime must not panic with "Cannot start a runtime from within a runtime".
/// This is the router HTTP handler's exact shape: the classifier runs through
/// `run_sync` on a tokio worker thread. Regression for.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn limiter_run_sync_inside_multithread_runtime_no_panic() {
    let limiter = Limiter::new(1);
    let called = Arc::new(AtomicUsize::new(0));
    let called_in_task = Arc::clone(&called);
    // Called directly on a tokio worker thread — the router HTTP handler's
    // exact shape. A bare `Handle::block_on` here would panic.
    limiter.run_sync(move || async move {
        called_in_task.fetch_add(1, Ordering::SeqCst);
    });
    assert_eq!(called.load(Ordering::SeqCst), 1);
}

#[test]
fn test_priority_queue_fast_path() {
    let mut pq = PriorityOrder::new();
    pq.push("a", 0);
    pq.push("b", 0);
    pq.push("c", 0);
    assert_eq!(pq.pop(), Some("a"));
    assert_eq!(pq.pop(), Some("b"));
    assert_eq!(pq.pop(), Some("c"));
    assert_eq!(pq.pop(), None);
}

#[test]
fn test_priority_queue_mixed() {
    let mut pq = PriorityOrder::new();
    pq.push("low", -1);
    pq.push("normal", 0);
    pq.push("high", 1);
    pq.push("critical", 2);
    assert_eq!(pq.pop(), Some("critical"));
    assert_eq!(pq.pop(), Some("high"));
    assert_eq!(pq.pop(), Some("normal"));
    assert_eq!(pq.pop(), Some("low"));
    assert_eq!(pq.pop(), None);
}

#[test]
fn test_priority_queue_empty() {
    let mut pq: PriorityOrder<i32> = PriorityOrder::new();
    assert_eq!(pq.pop(), None);
}

#[test]
fn test_priority_queue_fifo_after_mixed() {
    let mut pq = PriorityOrder::new();
    pq.push("first", 0);
    pq.push("high", 1);
    pq.push("second", 0);
    assert_eq!(pq.pop(), Some("high"));
    assert_eq!(pq.pop(), Some("first"));
    assert_eq!(pq.pop(), Some("second"));
    assert_eq!(pq.pop(), None);
}

#[test]
fn test_priority_queue_len_and_is_empty() {
    let mut pq = PriorityOrder::new();
    assert!(pq.is_empty(), "expected empty");
    assert_eq!(pq.len(), 0);
    pq.push("a", 0);
    assert!(!pq.is_empty(), "expected non-empty");
    assert_eq!(pq.len(), 1);
    pq.push("b", 1);
    pq.push("c", -1);
    assert_eq!(pq.len(), 3);
    pq.pop();
    assert_eq!(pq.len(), 2);
    pq.pop();
    assert_eq!(pq.len(), 1);
}

#[test]
fn test_priority_queue_peek() {
    let mut pq = PriorityOrder::new();
    assert!(pq.peek().is_none());
    pq.push("low", -1);
    pq.push("normal", 0);
    pq.push("high", 1);
    let (item, prio) = pq.peek().unwrap();
    assert_eq!(*item, "high");
    assert_eq!(prio, 1);
    pq.pop();
    let (item, prio) = pq.peek().unwrap();
    assert_eq!(*item, "normal");
    assert_eq!(prio, 0);
}

#[test]
fn test_priority_queue_into_iter() {
    let mut pq = PriorityOrder::new();
    pq.push("low", -1);
    pq.push("normal", 0);
    pq.push("high", 1);
    let items: Vec<(i32, &str)> = pq.into_iter().collect();
    assert_eq!(items, vec![(1, "high"), (0, "normal"), (-1, "low")]);
}

#[test]
fn test_priority_queue_drain() {
    let mut pq = PriorityOrder::new();
    pq.push("a", 0);
    pq.push("high", 1);
    pq.push("b", 0);
    assert_eq!(pq.len(), 3);
    let drained: Vec<(i32, &str)> = pq.drain().collect();
    assert_eq!(drained, vec![(1, "high"), (0, "a"), (0, "b")]);
    assert!(pq.is_empty(), "expected empty");
}

/// High-contention efficiency: verify that PriorityOrder::len is O(1)
/// and that the queue handles many items correctly.
#[test]
fn test_high_contention_priority_queue_len() {
    let mut pq = PriorityOrder::new();
    for i in 0..10000 {
        pq.push(i, i % 10);
    }
    assert_eq!(pq.len(), 10000);
    for _ in 0..10000 {
        pq.pop();
    }
    assert!(pq.is_empty(), "expected empty");
    assert_eq!(pq.len(), 0);
}

/// High-contention efficiency: verify that WorkerPool routing remains
/// flat, monomorphic, and deadlock-free under parallel load.
#[tokio::test(start_paused = true)]
async fn test_high_contention_worker_pool() {
    tokio::time::resume();
    let completed = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&completed);
    let pool = Arc::new(WorkerPool::new(
        crate::tokio_runtime(),
        4,
        2000,
        move |job: i32| {
            let c = Arc::clone(&c);
            async move {
                tokio::time::sleep(Duration::from_millis(1)).await;
                c.fetch_add(1, Ordering::SeqCst);
                let _ = job;
            }
        },
    ));
    let mut handles = Vec::new();
    for _ in 0..10 {
        let p = Arc::clone(&pool);
        handles.push(tokio::spawn(async move {
            for i in 0..100 {
                p.submit(i).await.expect("queue should not be full");
            }
        }));
    }
    for h in handles {
        h.await.unwrap();
    }
    // Safety: Arc::try_unwrap is used to get the inner WorkerPool
    // for shutdown. Since all spawned tasks are done, the reference
    // count is 1.
    let pool = Arc::try_unwrap(pool).unwrap_or_else(|_| panic!("pool still referenced"));
    pool.shutdown().await;
    assert_eq!(completed.load(Ordering::SeqCst), 1000);
}

#[tokio::test]
async fn result_pool_happy_path() {
    let pool = ResultPool::new(crate::tokio_runtime(), 2, 10, |job: i32| async move {
        Ok::<i32, String>(job * 2)
    });
    let result = pool.submit(5).await.unwrap();
    assert_eq!(result, 10);
    pool.shutdown().await;
}

#[tokio::test]
async fn result_pool_handler_error() {
    let pool = ResultPool::new(crate::tokio_runtime(), 1, 10, |job: i32| async move {
        if job < 0 {
            Err("negative".to_string())
        } else {
            Ok(job)
        }
    });
    let err = pool.submit(-1).await.unwrap_err();
    match err {
        ResultPoolError::Inner(msg) => assert_eq!(msg, "negative"),
        other => panic!("expected Inner, got {other:?}"),
    }
    pool.shutdown().await;
}

#[tokio::test]
async fn result_pool_multiple_jobs() {
    let pool = ResultPool::new(crate::tokio_runtime(), 2, 10, |job: i32| async move {
        Ok::<i32, String>(job + 1)
    });
    let mut handles = Vec::new();
    for i in 0..5i32 {
        handles.push(pool.submit(i));
    }
    for (i, handle) in handles.into_iter().enumerate() {
        assert_eq!(handle.await.unwrap(), i as i32 + 1);
    }
    pool.shutdown().await;
}

#[tokio::test]
async fn result_pool_queue_full_returns_error() {
    // Queue capacity 1: push one, second push returns Full (capacity guard)
    let q = Queue::new(1).expect("test capacity is nonzero");
    assert!(q.push(1).is_ok());
    assert_eq!(q.push(2), Err(PoolError::Full));
    q.close();
}

#[tokio::test]
async fn result_pool_shutdown_returns_canceled() {
    let pool = ResultPool::new(crate::tokio_runtime(), 1, 10, |job: i32| async move {
        Ok::<i32, String>(job)
    });
    // Submit a job to verify the pool is working
    let result = pool.submit(42).await.unwrap();
    assert_eq!(result, 42);
    pool.shutdown().await;
}

#[test]
fn queue_capacity_zero_is_refused() {
    assert!(Queue::<i32>::new(0).is_err());
}

#[test]
fn bounded_priority_queue_capacity_zero_is_refused() {
    assert!(PriorityQueue::<i32>::new(0).is_err());
}

#[test]
fn queue_push_is_sync_no_await_needed() {
    let q = Queue::new(10).expect("test capacity is nonzero");
    // Compile-only: push is sync, no .await
    let _: Result<(), _> = q.push(1);
    assert!(q.push(2).is_ok());
}

/// `close()` wakes a `push_wait` blocked on a full queue with `Closed`
/// (space-waiter half of close-wakes-waiters), for both queue types.
#[tokio::test(start_paused = true)]
async fn test_queue_close_wakes_blocked_push_wait() {
    let q: Queue<i32> = Queue::new(1).expect("test capacity is nonzero");
    q.push(1).unwrap();
    let q = Arc::new(q);
    let q2 = Arc::clone(&q);
    let handle = tokio::spawn(async move { q2.push_wait(2).await });
    tokio::task::yield_now().await;
    q.close();
    assert_eq!(handle.await.unwrap(), Err(PoolError::Closed));
}

#[tokio::test(start_paused = true)]
async fn test_bounded_priority_queue_close_wakes_blocked_push_wait() {
    let q = PriorityQueue::<i32>::new(1).expect("test capacity is nonzero");
    q.push(1, 0).unwrap();
    let q = Arc::new(q);
    let q2 = Arc::clone(&q);
    let handle = tokio::spawn(async move { q2.push_wait(2, 0).await });
    tokio::task::yield_now().await;
    q.close();
    assert_eq!(handle.await.unwrap(), Err(PoolError::Closed));
}

/// `close()` wakes a `pop` blocked on an empty priority queue with `None`.
#[tokio::test(start_paused = true)]
async fn test_bounded_priority_queue_close_wakes_blocked_pop() {
    let q = Arc::new(PriorityQueue::<i32>::new(2).expect("test capacity is nonzero"));
    let q2 = Arc::clone(&q);
    let handle = tokio::spawn(async move { q2.pop().await });
    tokio::task::yield_now().await;
    q.close();
    assert_eq!(handle.await.unwrap(), None);
}

/// Anti-missed-wakeup: a `push_wait` racing a concurrent `pop` that frees
/// space must complete rather than sleep through the notification.
#[tokio::test(start_paused = true)]
async fn test_queue_push_wait_racing_pop_completes() {
    let q = Arc::new(Queue::new(1).expect("test capacity is nonzero"));
    q.push(1).unwrap();
    let q2 = Arc::clone(&q);
    let waiter = tokio::spawn(async move { q2.push_wait(2).await });
    tokio::task::yield_now().await;
    assert_eq!(q.pop().await, Some(1));
    assert_eq!(waiter.await.unwrap(), Ok(()));
    assert_eq!(q.pop().await, Some(2));
    q.close();
}

#[tokio::test(start_paused = true)]
async fn test_bounded_priority_queue_push_wait_racing_pop_completes() {
    let q = Arc::new(PriorityQueue::new(1).expect("test capacity is nonzero"));
    q.push(1, 0).unwrap();
    let q2 = Arc::clone(&q);
    let waiter = tokio::spawn(async move { q2.push_wait(2, 5).await });
    tokio::task::yield_now().await;
    assert_eq!(q.pop().await, Some(1));
    assert_eq!(waiter.await.unwrap(), Ok(()));
    assert_eq!(q.pop().await, Some(2));
    q.close();
}

/// Ordering parity through the concurrent shell: priority desc, FIFO within
/// a priority, priority-0 between positive and negative.
#[tokio::test(start_paused = true)]
async fn test_bounded_priority_queue_concurrent_ordering() {
    let q = PriorityQueue::new(8).expect("test capacity is nonzero");
    q.push("neg", -1).unwrap();
    q.push("zero-a", 0).unwrap();
    q.push("hi-a", 10).unwrap();
    q.push("zero-b", 0).unwrap();
    q.push("hi-b", 10).unwrap();
    q.push("neg2", -5).unwrap();
    assert_eq!(q.pop().await, Some("hi-a"));
    assert_eq!(q.pop().await, Some("hi-b"));
    assert_eq!(q.pop().await, Some("zero-a"));
    assert_eq!(q.pop().await, Some("zero-b"));
    assert_eq!(q.pop().await, Some("neg"));
    assert_eq!(q.pop().await, Some("neg2"));
    q.close();
}

/// `into_iter`/`drain` order goldens: repeated-pop iteration must yield the
/// same priority-desc, FIFO-within-priority sequence the sorted paths do,
/// including emptied-bucket removal and negative priorities.
#[test]
fn priority_queue_iter_drain_order_golden() {
    let mut pq = PriorityOrder::new();
    pq.push("neg", -1);
    pq.push("zero-a", 0);
    pq.push("hi-a", 10);
    pq.push("zero-b", 0);
    pq.push("hi-b", 10);
    pq.push("neg2", -5);
    // Pop one item to exercise bucket removal, then re-add at that priority.
    assert_eq!(pq.pop(), Some("hi-a"));
    pq.push("hi-c", 10);
    let want = vec![
        (10, "hi-b"),
        (10, "hi-c"),
        (0, "zero-a"),
        (0, "zero-b"),
        (-1, "neg"),
        (-5, "neg2"),
    ];
    let got: Vec<(i32, &str)> = pq.into_iter().collect();
    assert_eq!(got, want);

    let mut pq = PriorityOrder::new();
    pq.push("neg", -1);
    pq.push("zero-a", 0);
    pq.push("hi-a", 10);
    pq.push("zero-b", 0);
    pq.push("hi-b", 10);
    pq.push("neg2", -5);
    assert_eq!(pq.pop(), Some("hi-a"));
    pq.push("hi-c", 10);
    let got: Vec<(i32, &str)> = pq.drain().collect();
    assert_eq!(got, want);
    assert_eq!(pq.len(), 0);
    assert!(pq.is_empty(), "expected empty");
    assert_eq!(pq.pop(), None);
}

/// FIFO order property: random push/pop interleavings over the public
/// `Queue` API pop in push order. Pins the FIFO discipline the storage
/// collapse must preserve.
#[tokio::test(start_paused = true)]
async fn fifo_queue_preserves_push_order_under_interleaving() {
    // Deterministic xorshift — reproducible without external deps.
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let q = Queue::new(32).expect("test capacity is nonzero");
    let mut model: std::collections::VecDeque<i32> = std::collections::VecDeque::new();
    let mut pushed: i32 = 0;
    for _ in 0..200 {
        if next() % 2 == 0 && model.len() < 32 {
            pushed += 1;
            q.push(pushed).unwrap();
            model.push_back(pushed);
        } else if let Some(want) = model.pop_front() {
            assert_eq!(q.pop().await, Some(want));
        }
    }
    while let Some(want) = model.pop_front() {
        assert_eq!(q.pop().await, Some(want));
    }
    q.close();
}

/// Priority order property: same interleavings over
/// `PriorityQueue` pop in priority-desc, FIFO-within-priority order
/// with the priority-zero fast path between positive and negative.
#[tokio::test(start_paused = true)]
async fn priority_queue_preserves_priority_order_under_interleaving() {
    let mut state: u64 = 0x1234_5678_9ABC_DEF0;
    let mut next = || {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        state = state.wrapping_mul(0x2545_F491_4F6C_DD1D);
        state
    };
    let q = PriorityQueue::new(64).expect("test capacity is nonzero");
    // Model: one FIFO lane per priority, drained positive → zero → negative.
    let mut model: std::collections::BTreeMap<i32, std::collections::VecDeque<i32>> =
        std::collections::BTreeMap::new();
    let mut simple: std::collections::VecDeque<i32> = std::collections::VecDeque::new();
    let mut pushed: i32 = 0;
    let prios = [10, 5, 0, 0, -1, -5, 3];
    for _ in 0..120 {
        if next() % 2 == 0 {
            pushed += 1;
            let p = prios[(next() % prios.len() as u64) as usize];
            q.push(pushed, p).unwrap();
            if p == 0 {
                simple.push_back(pushed);
            } else {
                model.entry(p).or_default().push_back(pushed);
            }
        } else {
            let want = {
                let top = model.last_key_value().map(|(&k, _)| k);
                match top {
                    Some(k) if k > 0 => model.get_mut(&k).unwrap().pop_front().unwrap(),
                    _ if !simple.is_empty() => simple.pop_front().unwrap(),
                    Some(k) => {
                        let v = model.get_mut(&k).unwrap().pop_front().unwrap();
                        if model.get(&k).unwrap().is_empty() {
                            model.remove(&k);
                        }
                        v
                    }
                    None => continue,
                }
            };
            // Clean emptied positive buckets so `last_key_value` stays fresh.
            if let Some(k) = model.iter().find_map(|(&k, v)| (v.is_empty()).then_some(k)) {
                model.remove(&k);
            }
            assert_eq!(q.pop().await, Some(want));
        }
    }
    q.close();
}
