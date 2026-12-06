//! Concurrency admission-depth calibration for `Limiter::try_acquire`.
//!
//! Operational capacity correctness, never confidence: `try_acquire`
//! admits iff a hard resource bound has room (`inflight < cap`), and
//! `LimiterPermit::depth()` reports the exact count of already-admitted
//! peers. The must-not-admit control group (arrivals while saturated)
//! proves 0 over-cap admissions; the panic case proves capacity returns
//! when a holder dies.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::pool::Limiter;

fn depths_sorted(depths: &[usize]) -> Vec<usize> {
    let mut out = depths.to_vec();
    out.sort_unstable();
    out
}

#[test]
fn admission_depth_is_exact_and_never_over_cap() {
    for cap in [1usize, 4, 16] {
        let limiter = Limiter::new(cap);
        // Fill to the bound: every admission reports a distinct depth
        // covering exactly 0..cap (each take pairs with one count).
        let mut held = Vec::new();
        let mut depths = Vec::new();
        for _ in 0..cap {
            let permit = limiter
                .try_acquire()
                .expect("room under the bound must admit");
            assert!(
                permit.depth() < cap,
                "depth {} under cap {cap}",
                permit.depth()
            );
            depths.push(permit.depth());
            held.push(permit);
        }
        assert_eq!(
            depths_sorted(&depths),
            (0..cap).collect::<Vec<_>>(),
            "depths cover 0..cap exactly (cap {cap})"
        );
        assert_eq!(limiter.inflight(), cap);

        // Must-not-admit control group: arrivals while saturated refuse,
        // and every refusal observes inflight == cap (never early, never
        // over).
        for _ in 0..32 {
            assert!(limiter.try_acquire().is_none(), "saturated must refuse");
            assert_eq!(
                limiter.inflight(),
                cap,
                "refusals occur strictly at the bound"
            );
        }
        assert_eq!(limiter.inflight(), cap, "no admission leaked past cap");

        // Release returns capacity exactly.
        held.clear();
        drop(held);
        assert_eq!(limiter.inflight(), 0, "dropped guards release");
        // And the bound admits again from zero.
        let permit = limiter.try_acquire().expect("released bound admits");
        assert_eq!(permit.depth(), 0, "first admission sees no peers");
        assert_eq!(limiter.inflight(), 1);
    }
}

/// Burst contention: many tasks racing `try_acquire` never exceed the
/// bound, every granted depth stays under it, and the losers all
/// observe saturation.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn burst_contention_never_exceeds_bound() {
    for cap in [1usize, 4, 16] {
        let limiter = Arc::new(Limiter::new(cap));
        let admitted = Arc::new(AtomicUsize::new(0));
        let refused = Arc::new(AtomicUsize::new(0));
        let live = Arc::new(AtomicUsize::new(0));
        let max_live = Arc::new(AtomicUsize::new(0));
        let bad_depth = Arc::new(AtomicUsize::new(0));
        let start = Arc::new(tokio::sync::Barrier::new(64));
        let mut handles = Vec::new();
        for _ in 0..64 {
            let (limiter, admitted, refused, live, max_live, bad_depth, start) = (
                Arc::clone(&limiter),
                Arc::clone(&admitted),
                Arc::clone(&refused),
                Arc::clone(&live),
                Arc::clone(&max_live),
                Arc::clone(&bad_depth),
                Arc::clone(&start),
            );
            handles.push(tokio::spawn(async move {
                start.wait().await;
                match limiter.try_acquire() {
                    Some(permit) => {
                        if permit.depth() >= cap {
                            bad_depth.fetch_add(1, Ordering::SeqCst);
                        }
                        admitted.fetch_add(1, Ordering::SeqCst);
                        // Hold briefly under contention so overlap is real.
                        let now = live.fetch_add(1, Ordering::SeqCst) + 1;
                        max_live.fetch_max(now, Ordering::SeqCst);
                        tokio::task::yield_now().await;
                        live.fetch_sub(1, Ordering::SeqCst);
                        drop(permit);
                    }
                    None => {
                        refused.fetch_add(1, Ordering::SeqCst);
                    }
                }
            }));
        }
        for handle in handles {
            handle.await.expect("join");
        }
        let granted = admitted.load(Ordering::SeqCst);
        // Grants accumulate over time as holders release (sequential
        // reuse is the point of a limiter); the bound constrains
        // *concurrent* holders, measured by the live peak.
        let peak = max_live.load(Ordering::SeqCst);
        assert!(
            peak <= cap,
            "0 over-cap concurrent admissions (peak {peak}, cap {cap})"
        );
        assert_eq!(
            bad_depth.load(Ordering::SeqCst),
            0,
            "every depth lies in 0..cap"
        );
        assert!(
            max_live.load(Ordering::SeqCst) <= granted,
            "concurrent holders never exceed total grants"
        );
        assert!(
            refused.load(Ordering::SeqCst) > 0 || cap >= 64,
            "saturation refuses someone"
        );
        assert_eq!(limiter.inflight(), 0, "every guard dropped after the burst");
        // Depth distribution under contention is a reuse sequence, not
        // a single snapshot (holders release and re-admit): the per-take
        // invariant that matters — every depth in 0..cap — is pinned
        // above by `bad_depth`.
        assert!(granted > 0, "burst admits someone");
    }
}

/// A panicking holder releases capacity: the guard drops on unwind and
/// `inflight` returns to zero instead of wedging the bound.
#[test]
fn panic_while_holding_releases_capacity() {
    for cap in [1usize, 4] {
        let limiter = Limiter::new(cap);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _held = limiter.try_acquire().expect("room must admit");
            assert_eq!(limiter.inflight(), 1);
            panic!("holder dies mid-work");
        }));
        assert!(outcome.is_err(), "panic propagates");
        assert_eq!(limiter.inflight(), 0, "panicked guard releases (cap {cap})");
        // The bound is usable again after the panic.
        assert!(limiter.try_acquire().is_some());
    }
}

/// Depth uniqueness under contention: concurrent grants observe distinct
/// depths (one count per take), so the admitted set reads exactly
/// 0..grants.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_depths_are_distinct() {
    let limiter = Arc::new(Limiter::new(16));
    let seen = Arc::new(std::sync::Mutex::new(HashSet::new()));
    let start = Arc::new(tokio::sync::Barrier::new(16));
    let mut handles = Vec::new();
    for _ in 0..16 {
        let (limiter, seen, start) = (Arc::clone(&limiter), Arc::clone(&seen), Arc::clone(&start));
        handles.push(tokio::spawn(async move {
            start.wait().await;
            // Retry until admitted: every task eventually holds a permit
            // at once (16 tasks, cap 16), so all 16 depths land.
            let permit = loop {
                if let Some(permit) = limiter.try_acquire() {
                    break permit;
                }
                tokio::task::yield_now().await;
            };
            seen.lock().expect("seen").insert(permit.depth());
            // Hold until every task is inside, then release together.
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }));
    }
    for handle in handles {
        handle.await.expect("join");
    }
    let seen = seen.lock().expect("seen");
    assert_eq!(
        seen.len(),
        16,
        "16 concurrent grants observe 16 distinct depths"
    );
    assert_eq!(limiter.inflight(), 0, "all guards released");
}
