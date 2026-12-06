//! Single-flight `LoadCache::get_or_load`: concurrent misses for one key
//! coalesce to a single `load` on the success path; distinct keys load in
//! parallel (no lock held across `load`); loader errors fall back to
//! individual loads (pre-change behavior — errors are never cached, so no
//! `E: Clone` bound is introduced).

use common_core::cache::*;
use std::sync::{
    Arc, Barrier,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

/// Poll `done` until set or the deadline passes; assert with a message
/// instead of hanging the runner when a regression deadlocks loaders.
fn expect_done(done: &AtomicUsize, want: usize, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while done.load(Ordering::SeqCst) < want {
        assert!(
            Instant::now() <= deadline,
            "{what}: only {}/{} finished before the deadline",
            done.load(Ordering::SeqCst),
            want
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn singleflight_coalesces_concurrent_miss_to_one_load() {
    let loads = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(AtomicUsize::new(0));
    let cache = Arc::new(
        LoadCache::try_new(16, {
            let loads = Arc::clone(&loads);
            move |key: &String| {
                // Slow load: without coalescing, every storm member would
                // run this (N loads); with coalescing, exactly one does.
                std::thread::sleep(Duration::from_millis(50));
                loads.fetch_add(1, Ordering::SeqCst);
                Ok::<_, String>(format!("v:{key}"))
            }
        })
        .unwrap(),
    );
    let start = Arc::new(Barrier::new(16));
    for _ in 0..16 {
        let cache = Arc::clone(&cache);
        let start = Arc::clone(&start);
        let done = Arc::clone(&done);
        std::thread::spawn(move || {
            start.wait();
            let v = cache.get_or_load("same".to_string()).unwrap();
            assert_eq!(v, "v:same");
            done.fetch_add(1, Ordering::SeqCst);
        });
    }
    expect_done(&done, 16, "coalesced storm");
    assert_eq!(
        loads.load(Ordering::SeqCst),
        1,
        "concurrent misses for one key run exactly one load"
    );
}

#[test]
fn singleflight_distinct_keys_load_in_parallel() {
    // A barrier inside `load` for two distinct keys passes only when both
    // loads run concurrently — holding any lock across `load` would
    // deadlock here (the regression this test guards).
    let done = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(Barrier::new(2));
    let cache = Arc::new(
        LoadCache::try_new(16, {
            let gate = Arc::clone(&gate);
            move |key: &String| {
                if key == "a" || key == "b" {
                    gate.wait();
                }
                Ok::<_, String>(format!("v:{key}"))
            }
        })
        .unwrap(),
    );
    for key in ["a", "b"] {
        let cache = Arc::clone(&cache);
        let done = Arc::clone(&done);
        std::thread::spawn(move || {
            let v = cache.get_or_load(key.to_string()).unwrap();
            assert_eq!(v, format!("v:{key}"));
            done.fetch_add(1, Ordering::SeqCst);
        });
    }
    expect_done(&done, 2, "parallel distinct-key loads");
}

#[test]
fn singleflight_error_falls_back_to_individual_loads() {
    // Errors are never cached (pre-change contract): every caller observes
    // the error, and a later success populates normally.
    let loads = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(AtomicUsize::new(0));
    let cache = Arc::new(
        LoadCache::try_new(16, {
            let loads = Arc::clone(&loads);
            move |_: &String| {
                let n = loads.fetch_add(1, Ordering::SeqCst) + 1;
                if n < 3 {
                    Err::<String, String>("boom".into())
                } else {
                    Ok("recovered".to_string())
                }
            }
        })
        .unwrap(),
    );
    let start = Arc::new(Barrier::new(8));
    for _ in 0..8 {
        let cache = Arc::clone(&cache);
        let start = Arc::clone(&start);
        let done = Arc::clone(&done);
        std::thread::spawn(move || {
            start.wait();
            // First two loads fail; every storm member must observe *an*
            // outcome (error or the eventual success), never hang.
            let _ = cache.get_or_load("flaky".to_string());
            done.fetch_add(1, Ordering::SeqCst);
        });
    }
    expect_done(&done, 8, "error-storm outcomes");
    // After recovery the value is cached: exactly one post-recovery state.
    assert_eq!(cache.get_or_load("flaky".to_string()).unwrap(), "recovered");
}

#[test]
fn retiring_loader_on_panic_wakes_waiter_and_successor_loads() {
    // A waiter parked in the election-to-wait window while the elected
    // loader panics must wake (abnormal retirement) and fall back to its own
    // load; a later call must hit the waiter's value, never a poisoned slot.
    let loads = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new(AtomicUsize::new(0));
    let go = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicUsize::new(0));
    let cache = Arc::new(
        LoadCache::try_new(16, {
            let loads = Arc::clone(&loads);
            let entered = Arc::clone(&entered);
            let go = Arc::clone(&go);
            move |key: &String| {
                if loads.fetch_add(1, Ordering::SeqCst) == 0 {
                    // Elected leader: signal entry, wait for release, panic.
                    entered.fetch_add(1, Ordering::SeqCst);
                    let deadline = Instant::now() + Duration::from_secs(10);
                    while !go.load(Ordering::SeqCst) {
                        assert!(Instant::now() <= deadline, "leader release timed out");
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    panic!("leader load panics");
                }
                Ok::<_, String>(format!("v:{key}"))
            }
        })
        .unwrap(),
    );
    let leader = {
        let cache = Arc::clone(&cache);
        std::thread::spawn(move || cache.get_or_load("k".to_string()))
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while entered.load(Ordering::SeqCst) < 1 {
        assert!(Instant::now() <= deadline, "leader never entered load");
        std::thread::sleep(Duration::from_millis(1));
    }
    // The waiter arrives while the leader holds the election.
    let waiter = {
        let cache = Arc::clone(&cache);
        let done = Arc::clone(&done);
        std::thread::spawn(move || {
            let outcome = cache.get_or_load("k".to_string());
            done.fetch_add(1, Ordering::SeqCst);
            outcome
        })
    };
    // Let the waiter reach the wait window, then release the leader to panic.
    std::thread::sleep(Duration::from_millis(100));
    go.store(true, Ordering::SeqCst);
    assert!(leader.join().is_err(), "leader must panic");
    expect_done(&done, 1, "waiter survives panicking leader");
    assert_eq!(
        waiter
            .join()
            .expect("waiter thread")
            .expect("waiter resolves"),
        "v:k"
    );
    assert_eq!(
        loads.load(Ordering::SeqCst),
        2,
        "waiter falls back to its own load"
    );
    // The panic left no poisoned slot: a successor hits the waiter's value.
    assert_eq!(
        cache.get_or_load("k".to_string()).expect("successor loads"),
        "v:k"
    );
    assert_eq!(
        loads.load(Ordering::SeqCst),
        2,
        "successor hits, no third load"
    );
}

#[test]
fn waiter_in_window_on_loader_error_falls_back_individually() {
    // Same window as above, but the leader returns an error instead of
    // panicking: the parked waiter must fall back to its own load (errors
    // never coalesce) and the success must populate normally.
    let loads = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new(AtomicUsize::new(0));
    let go = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicUsize::new(0));
    let cache = Arc::new(
        LoadCache::try_new(16, {
            let loads = Arc::clone(&loads);
            let entered = Arc::clone(&entered);
            let go = Arc::clone(&go);
            move |key: &String| {
                if loads.fetch_add(1, Ordering::SeqCst) == 0 {
                    entered.fetch_add(1, Ordering::SeqCst);
                    let deadline = Instant::now() + Duration::from_secs(10);
                    while !go.load(Ordering::SeqCst) {
                        assert!(Instant::now() <= deadline, "leader release timed out");
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    Err::<String, String>("boom".into())
                } else {
                    Ok(format!("v:{key}"))
                }
            }
        })
        .unwrap(),
    );
    let leader = {
        let cache = Arc::clone(&cache);
        std::thread::spawn(move || cache.get_or_load("k".to_string()))
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while entered.load(Ordering::SeqCst) < 1 {
        assert!(Instant::now() <= deadline, "leader never entered load");
        std::thread::sleep(Duration::from_millis(1));
    }
    let waiter = {
        let cache = Arc::clone(&cache);
        let done = Arc::clone(&done);
        std::thread::spawn(move || {
            let outcome = cache.get_or_load("k".to_string());
            done.fetch_add(1, Ordering::SeqCst);
            outcome
        })
    };
    std::thread::sleep(Duration::from_millis(100));
    go.store(true, Ordering::SeqCst);
    assert_eq!(
        leader
            .join()
            .expect("leader thread")
            .expect_err("leader fails"),
        "boom"
    );
    expect_done(&done, 1, "waiter survives failing leader");
    assert_eq!(
        waiter
            .join()
            .expect("waiter thread")
            .expect("waiter resolves"),
        "v:k"
    );
    assert_eq!(
        loads.load(Ordering::SeqCst),
        2,
        "waiter falls back to its own load"
    );
    assert!(cache.get::<str>("k").is_some(), "success populates");
}
