//! `AsyncLoadCache` singleflight pins: concurrent misses share one success,
//! errors are never shared or cached, and a cancelled leader wakes waiters
//! into a fresh election. A shared-error or shared-panic test would falsely
//! pass a change that caches failures, so these pin the error-transparent
//! contract directly.

use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

#[test]
fn in_memory_cache_keeps_try_new_spelling() {
    // Constructor-spelling pin: in-memory caches construct via fallible
    // `try_new` (zero capacity refused via the shared
    // `nonzero_capacity` helper); file-backed caches use `open` /
    // `open_in_memory`. A future `open` on an in-memory cache is then a
    // reviewed change, not drift.
    assert!(AsyncLoadCache::<String, String, String>::try_new(0).is_err());
    assert!(AsyncLoadCache::<String, String, String>::try_new(4).is_ok());
}

#[tokio::test]
async fn concurrent_misses_share_one_success() {
    let cache = Arc::new(AsyncLoadCache::<String, String, String>::try_new(16).expect("capacity"));
    let calls = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(tokio::sync::Notify::new());
    let mut handles = Vec::new();
    for _ in 0..8 {
        let cache = Arc::clone(&cache);
        let calls = Arc::clone(&calls);
        let gate = Arc::clone(&gate);
        handles.push(tokio::spawn(async move {
            cache
                .get_or_compute("k".to_string(), async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    gate.notified().await;
                    Ok::<_, String>("v".to_string())
                })
                .await
        }));
    }
    // Let every task reach the election before releasing the leader.
    tokio::time::sleep(Duration::from_millis(50)).await;
    gate.notify_waiters();
    for handle in handles {
        let outcome = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("no hang")
            .expect("join");
        assert_eq!(outcome, Ok("v".to_string()));
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "one leader computes, seven waiters share"
    );
    assert_eq!(cache.get("k").as_deref(), Some("v"));
}

#[tokio::test]
async fn errors_are_neither_shared_nor_cached() {
    let cache = AsyncLoadCache::<String, String, String>::try_new(16).expect("capacity");
    let calls = Arc::new(AtomicUsize::new(0));
    for _ in 0..2 {
        let calls = Arc::clone(&calls);
        let err = cache
            .get_or_compute("k".to_string(), async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Err::<String, _>("boom".to_string())
            })
            .await
            .expect_err("compute fails");
        assert_eq!(err, "boom");
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "the waiter falls back to its own compute; errors never coalesce"
    );
    assert!(
        cache.get("k").is_none(),
        "failures never populate the cache"
    );
}

#[tokio::test]
async fn cancelled_leader_wakes_waiters_into_fresh_election() {
    let cache = Arc::new(AsyncLoadCache::<String, String, String>::try_new(16).expect("capacity"));
    let gate = Arc::new(tokio::sync::Notify::new());
    let cache_leader = Arc::clone(&cache);
    let gate_leader = Arc::clone(&gate);
    let leader = tokio::spawn(async move {
        cache_leader
            .get_or_compute("k".to_string(), async move {
                gate_leader.notified().await;
                Ok::<_, String>("stale".to_string())
            })
            .await
    });
    // Give the leader time to win the election and park on the gate.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let cache_waiter = Arc::clone(&cache);
    let waiter = tokio::spawn(async move {
        cache_waiter
            .get_or_compute("k".to_string(), async move {
                Ok::<_, String>("fresh".to_string())
            })
            .await
    });
    // Let the waiter join the leader's election, then cancel the leader.
    tokio::time::sleep(Duration::from_millis(50)).await;
    leader.abort();
    let _ = leader.await;
    let outcome = tokio::time::timeout(Duration::from_secs(5), waiter)
        .await
        .expect("waiter must not strand on a cancelled leader")
        .expect("join");
    assert_eq!(outcome, Ok("fresh".to_string()));
    assert_eq!(cache.get("k").as_deref(), Some("fresh"));
}

#[tokio::test]
async fn panicking_leader_wakes_waiters_into_fresh_election() {
    // Panic is the async twin of the sync loader-panic window: waiters
    // parked on the leader's slot must wake on abnormal retirement and elect
    // a successor instead of stranding.
    let cache = Arc::new(AsyncLoadCache::<String, String, String>::try_new(16).expect("capacity"));
    let gate = Arc::new(tokio::sync::Notify::new());
    let cache_leader = Arc::clone(&cache);
    let gate_leader = Arc::clone(&gate);
    let leader = tokio::spawn(async move {
        cache_leader
            .get_or_compute("k".to_string(), async move {
                gate_leader.notified().await;
                panic!("leader compute panics");
                #[allow(unreachable_code)]
                Ok::<_, String>("stale".to_string())
            })
            .await
    });
    // Give the leader time to win the election and park on the gate.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let cache_waiter = Arc::clone(&cache);
    let waiter = tokio::spawn(async move {
        cache_waiter
            .get_or_compute("k".to_string(), async move {
                Ok::<_, String>("fresh".to_string())
            })
            .await
    });
    // Let the waiter join the leader's election, then release the leader
    // into its panic.
    tokio::time::sleep(Duration::from_millis(50)).await;
    gate.notify_waiters();
    let leader_outcome = leader.await;
    assert!(leader_outcome.is_err(), "leader must panic");
    let outcome = tokio::time::timeout(Duration::from_secs(5), waiter)
        .await
        .expect("waiter must not strand on a panicking leader")
        .expect("join");
    assert_eq!(outcome, Ok("fresh".to_string()));
    assert_eq!(cache.get("k").as_deref(), Some("fresh"));
}

#[tokio::test]
async fn rejected_values_are_usable_once_never_stored() {
    // Admission control: a value the `admit` predicate refuses is still
    // returned to this caller once, but never populates the cache, so the
    // next miss recomputes.
    let cache = AsyncLoadCache::<String, String, String>::try_new(16).expect("capacity");
    let calls = Arc::new(AtomicUsize::new(0));
    for _ in 0..2 {
        let calls = Arc::clone(&calls);
        let value = cache
            .get_or_compute_with(
                "k".to_string(),
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, String>("v".to_string())
                },
                |_| false,
            )
            .await
            .expect("rejected value still usable once");
        assert_eq!(value, "v");
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "rejected values never populate the cache"
    );
    assert!(cache.get("k").is_none(), "nothing stored on refusal");
    // An admitted value stores normally.
    let stored = cache
        .get_or_compute_with(
            "k".to_string(),
            async { Ok::<_, String>("v".to_string()) },
            |_| true,
        )
        .await
        .expect("admitted");
    assert_eq!(stored, "v");
    assert_eq!(cache.get("k").as_deref(), Some("v"));
}

#[tokio::test]
async fn status_distinguishes_leader_from_waiter() {
    let cache = Arc::new(AsyncLoadCache::<String, String, String>::try_new(16).expect("capacity"));
    let gate = Arc::new(tokio::sync::Notify::new());
    let g = Arc::clone(&gate);
    let c = Arc::clone(&cache);
    let leader = tokio::spawn(async move {
        c.get_or_compute_with_status(
            "k".to_string(),
            async move {
                g.notified().await;
                Ok::<_, String>("v".to_string())
            },
            |_| true,
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let c2 = Arc::clone(&cache);
    let waiter = tokio::spawn(async move {
        c2.get_or_compute_with_status(
            "k".to_string(),
            async { Ok::<_, String>("w".to_string()) },
            |_| true,
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    gate.notify_waiters();
    let waiter = tokio::time::timeout(Duration::from_secs(5), waiter)
        .await
        .expect("no hang")
        .expect("join")
        .expect("waiter shares");
    assert_eq!(waiter, ("v".to_string(), true));
    let leader = tokio::time::timeout(Duration::from_secs(5), leader)
        .await
        .expect("no hang")
        .expect("join")
        .expect("leader ok");
    assert_eq!(leader, ("v".to_string(), false));
}

#[tokio::test]
async fn singleflight_elects_exactly_one_leader() {
    // Ten concurrent electors for one key: exactly one observes Leader;
    // the rest observe Waited after the leader's guard drops.
    let flight = Arc::new(Singleflight::<String>::new());
    let leaders = Arc::new(AtomicUsize::new(0));
    let waited = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();
    for _ in 0..10 {
        let flight = Arc::clone(&flight);
        let leaders = Arc::clone(&leaders);
        let waited = Arc::clone(&waited);
        handles.push(tokio::spawn(async move {
            match flight.elect("k".to_string()).await {
                Election::Leader(guard) => {
                    leaders.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    drop(guard);
                }
                Election::Waited => {
                    waited.fetch_add(1, Ordering::SeqCst);
                }
            }
        }));
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        for h in handles {
            let _ = h.await;
        }
    })
    .await
    .expect("election completes");
    assert_eq!(leaders.load(Ordering::SeqCst), 1, "exactly one leader");
    assert_eq!(waited.load(Ordering::SeqCst), 9, "the rest wait");
}

#[tokio::test]
async fn singleflight_cancelled_leader_releases_waiters_into_reelection() {
    // A leader that is aborted while holding its guard must retire the
    // election: the waiter observes Waited, and a fresh elect wins Leader.
    let flight = Arc::new(Singleflight::<String>::new());
    let f = Arc::clone(&flight);
    let leader = tokio::spawn(async move {
        match f.elect("k".to_string()).await {
            Election::Leader(_guard) => {
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
            Election::Waited => panic!("first elector must lead"),
        }
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    let f = Arc::clone(&flight);
    let waiter = tokio::spawn(async move { f.elect("k".to_string()).await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    leader.abort();
    let outcome = tokio::time::timeout(Duration::from_secs(5), waiter)
        .await
        .expect("waiter must wake on leader abort")
        .expect("join");
    assert!(
        matches!(outcome, Election::Waited),
        "abort retires the election"
    );
    let outcome = tokio::time::timeout(Duration::from_secs(5), flight.elect("k".to_string()))
        .await
        .expect("re-election completes");
    assert!(
        matches!(outcome, Election::Leader(_)),
        "fresh election after abort wins Leader"
    );
}

#[tokio::test]
async fn singleflight_panicking_leader_wakes_waiters() {
    // A leader that panics while holding its guard must still retire: the
    // waiter observes Waited instead of stranding.
    let flight = Arc::new(Singleflight::<String>::new());
    let f = Arc::clone(&flight);
    let leader = tokio::spawn(async move {
        let _guard = match f.elect("k".to_string()).await {
            Election::Leader(guard) => guard,
            Election::Waited => panic!("first elector must lead"),
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        panic!("leader panic");
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    let f = Arc::clone(&flight);
    let waiter = tokio::spawn(async move { f.elect("k".to_string()).await });
    let _ = leader.await;
    let outcome = tokio::time::timeout(Duration::from_secs(5), waiter)
        .await
        .expect("waiter must wake on leader panic")
        .expect("join");
    assert!(
        matches!(outcome, Election::Waited),
        "panic retires the election"
    );
}
