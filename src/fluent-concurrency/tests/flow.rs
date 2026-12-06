use super::*;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

#[tokio::test(start_paused = true)]
async fn send_returns_the_closure_result() {
    let (sender, _receiver) = new(CreditSpec {
        initial: 1,
        more_after: 1,
    });
    let result = sender.send(|| async { 42 }).await;
    assert_eq!(result, 42);
}

#[tokio::test(start_paused = true)]
async fn credit_decrements_per_send_until_zero() {
    let (sender, _receiver) = new(CreditSpec {
        initial: 3,
        more_after: 10,
    });
    assert_eq!(sender.current_credit(), 3);
    assert!(!sender.is_blocked());
    sender.send(|| async {}).await;
    assert_eq!(sender.current_credit(), 2);
    sender.send(|| async {}).await;
    assert_eq!(sender.current_credit(), 1);
    sender.send(|| async {}).await;
    assert_eq!(sender.current_credit(), 0);
}

#[tokio::test(start_paused = true)]
async fn receiver_counter_accumulates_below_more_after_without_bump() {
    // more_after=5: the first four recv()s must NOT produce a bump, so a
    // blocked send stays blocked (credit stays 0).
    let (sender, receiver) = new(CreditSpec {
        initial: 1,
        more_after: 5,
    });
    sender.send(|| async {}).await; // consume the single initial credit
    assert_eq!(sender.current_credit(), 0);
    let sender = Arc::new(sender);
    let s = Arc::clone(&sender);
    let blocked = tokio::spawn(async move {
        s.send(|| async {}).await;
    });
    tokio::time::sleep(Duration::from_millis(10)).await; // let the send reach the block
    assert!(sender.is_blocked());
    for _ in 0..4 {
        receiver.recv();
    }
    assert!(sender.is_blocked(), "no bump until more_after is reached");
    receiver.recv(); // 5th recv -> bump(5)
    blocked.await.expect("sender completes");
    assert!(!sender.is_blocked());
    // The bump restored `more_after` (5) and the send consumed one.
    assert_eq!(sender.current_credit(), 4);
}

#[tokio::test(start_paused = true)]
async fn more_after_one_bumps_every_recv() {
    // more_after=1: every recv restores a single credit, so a producer and
    // consumer can ping-pong indefinitely without deadlock.
    let (sender, receiver) = new(CreditSpec {
        initial: 1,
        more_after: 1,
    });
    let counter = Arc::new(AtomicUsize::new(0));
    for _ in 0..5 {
        let c = Arc::clone(&counter);
        sender
            .send(|| async move {
                c.fetch_add(1, Ordering::SeqCst);
            })
            .await;
        receiver.recv();
    }
    assert_eq!(counter.load(Ordering::SeqCst), 5);
    assert_eq!(sender.current_credit(), 0);
}

#[tokio::test(start_paused = true)]
async fn exhausted_credit_blocks_send_until_bump() {
    let (sender, receiver) = new(CreditSpec {
        initial: 1,
        more_after: 2,
    });
    sender.send(|| async {}).await; // exhaust the single initial credit
    let sender = Arc::new(sender);
    let s = Arc::clone(&sender);
    let handle = tokio::spawn(async move {
        s.send(|| async {}).await;
        assert!(!s.is_blocked());
    });
    // Give the blocked sender time to mark itself blocked.
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    assert!(sender.is_blocked());
    assert_eq!(sender.current_credit(), 0);
    receiver.recv();
    receiver.recv();
    handle.await.expect("sender completes");
    assert!(!sender.is_blocked());
}

#[tokio::test(start_paused = true)]
async fn is_blocked_flag_tracks_block_state() {
    let (sender, receiver) = new(CreditSpec {
        initial: 1,
        more_after: 1,
    });
    assert!(!sender.is_blocked());
    sender.send(|| async {}).await;
    let sender = Arc::new(sender);
    let s = Arc::clone(&sender);
    let handle = tokio::spawn(async move {
        s.send(|| async {}).await;
    });
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    assert!(sender.is_blocked(), "blocked after credit exhausted");
    receiver.recv();
    handle.await.expect("sender completes");
    assert!(!sender.is_blocked(), "unblocked after the bump");
}

#[tokio::test(start_paused = true)]
async fn queued_bumps_are_consumed_on_demand() {
    // recv() bumps are delivered through the channel, not applied to the
    // atomic eagerly: a send that needs credit drains the queued bumps.
    let (sender, receiver) = new(CreditSpec {
        initial: 1,
        more_after: 1,
    });
    sender.send(|| async {}).await; // exhaust initial credit
    receiver.recv(); // bump(1) queued
    receiver.recv(); // bump(1) queued
    // Each send consumes exactly one queued bump; both complete without
    // needing another recv.
    for _ in 0..2 {
        sender.send(|| async {}).await;
    }
    assert_eq!(sender.current_credit(), 0);
}

#[tokio::test(start_paused = true)]
async fn producer_consumer_end_to_end() {
    // Channel-level integration (moved from the milestone suite so the
    // channel contract lives in one home): ten sends against ten recvs —
    // every send runs exactly once, every recv is consumed.
    let (sender, receiver) = new(CreditSpec {
        initial: 5,
        more_after: 3,
    });
    // Keep a receiver handle alive until the producer has finished: a
    // closed flow refuses new acquisitions, and the consumer's last recv
    // can otherwise race ahead of the producer's final send.
    let receiver = Arc::new(receiver);

    let sent = Arc::new(AtomicUsize::new(0));
    let received = Arc::new(AtomicUsize::new(0));

    let s = Arc::clone(&sent);
    let r = Arc::clone(&received);

    let producer = tokio::spawn(async move {
        for _ in 0..10 {
            let s = Arc::clone(&s);
            sender
                .send(|| async move {
                    s.fetch_add(1, Ordering::SeqCst);
                })
                .await;
        }
    });

    let consumer = {
        let receiver = Arc::clone(&receiver);
        tokio::spawn(async move {
            for _ in 0..10 {
                receiver.recv();
                r.fetch_add(1, Ordering::SeqCst);
            }
        })
    };

    producer.await.unwrap();
    consumer.await.unwrap();

    assert_eq!(sent.load(Ordering::SeqCst), 10);
    assert_eq!(received.load(Ordering::SeqCst), 10);
}

#[tokio::test(start_paused = true)]
async fn m4_credit_flow_contract_restored() {
    // Restored `m4.rs` contract in one home: initial credit allows N sends,
    // `more_after` bumps after that many recvs, exhaustion blocks until
    // the bump, and the 10-item end-to-end above proves liveness.
    let (sender, receiver) = new(CreditSpec {
        initial: 2,
        more_after: 2,
    });
    assert_eq!(sender.current_credit(), 2);
    sender.send(|| async {}).await;
    sender.send(|| async {}).await;
    assert_eq!(sender.current_credit(), 0);
    let sender = Arc::new(sender);
    let s = Arc::clone(&sender);
    let blocked = tokio::spawn(async move {
        s.send(|| async {}).await;
    });
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(sender.is_blocked(), "exhausted credit blocks");
    receiver.recv();
    // One recv below `more_after`: still blocked.
    assert!(sender.is_blocked(), "no bump until more_after recvs");
    receiver.recv();
    blocked.await.expect("bump unblocks");
    assert!(!sender.is_blocked());
}

#[tokio::test(start_paused = true)]
async fn more_after_one_bumps_each_recv() {
    // Minimal `more_after=1` oracle (from deleted `m4.rs`): every recv
    // bumps, so credit accounting is `0 -> +1 -> 0` per send.
    let (sender, receiver) = new(CreditSpec {
        initial: 2,
        more_after: 1,
    });
    assert_eq!(sender.current_credit(), 2);
    sender.send(|| async {}).await;
    assert_eq!(sender.current_credit(), 1);
    sender.send(|| async {}).await;
    assert_eq!(sender.current_credit(), 0);
    let sender = Arc::new(sender);
    let s = Arc::clone(&sender);
    let handle = tokio::spawn(async move {
        s.send(|| async {}).await;
    });
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(sender.is_blocked());
    receiver.recv();
    handle.await.expect("bump unblocks");
    assert_eq!(sender.current_credit(), 0);
    assert!(!sender.is_blocked());
}

/// Contention: many tasks racing `try_acquire` never see a spurious
/// refusal while credit remains.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn contention_try_acquire_never_spurious() {
    let (sender, _receiver) = new(CreditSpec {
        initial: 50_000,
        more_after: 50_000,
    });
    let sender = Arc::new(sender);
    let mut handles = Vec::new();
    for _ in 0..4 {
        let s = Arc::clone(&sender);
        handles.push(tokio::spawn(async move {
            let mut spurious = 0usize;
            for _ in 0..5_000 {
                if s.try_acquire().is_none() {
                    spurious += 1;
                } else {
                    // Hold the permit without committing: drop refunds,
                    // keeping the ledger stable for the count.
                }
            }
            spurious
        }));
    }
    let mut total = 0usize;
    for h in handles {
        total += h.await.expect("join");
    }
    assert_eq!(total, 0, "no spurious refusal while credit remains");
}

/// A dropped receiver surfaces as a closed flow, never a spin.
#[tokio::test(start_paused = true)]
async fn receiver_drop_surfaces_closed() {
    let (sender, receiver) = new(CreditSpec {
        initial: 1,
        more_after: 1,
    });
    drop(receiver);
    assert!(sender.try_acquire().is_none());
    assert!(matches!(
        sender.acquire_checked().await,
        Err(crate::flow::CreditClosed)
    ));
}

/// A dropped receiver closes the flow even when unconsumed credit remains:
/// no permit may be issued against a consumer that will never run.
#[tokio::test(start_paused = true)]
async fn receiver_drop_with_credit_surfaces_closed() {
    let (sender, receiver) = new(CreditSpec {
        initial: 1,
        more_after: 1,
    });
    drop(receiver);
    assert!(sender.try_acquire().is_none());
    assert!(matches!(
        sender.acquire_checked().await,
        Err(crate::flow::CreditClosed)
    ));
}

/// The checked send path refuses before running its closure when closed.
#[tokio::test(start_paused = true)]
async fn send_checked_on_closed_flow_does_not_run_op() {
    let (sender, receiver) = new(CreditSpec {
        initial: 1,
        more_after: 1,
    });
    drop(receiver);
    let ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = std::sync::Arc::clone(&ran);
    let outcome = sender
        .send_checked(|| async move {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        })
        .await;
    assert!(outcome.is_err());
    assert!(
        !ran.load(std::sync::atomic::Ordering::SeqCst),
        "closed flow must not run the operation"
    );
}

/// Zero refill is refused at construction instead of parking senders.
#[test]
fn try_new_rejects_zero_more_after() {
    assert!(
        crate::flow::try_new(CreditSpec {
            initial: 1,
            more_after: 0,
        })
        .is_err()
    );
}

/// Zero initial credit is a dead flow: rejected at construction.
#[test]
fn try_new_rejects_zero_initial() {
    assert!(
        crate::flow::try_new(CreditSpec {
            initial: 0,
            more_after: 1,
        })
        .is_err()
    );
}

#[tokio::test(start_paused = true)]
async fn dropping_parked_acquire_resets_blocked() {
    // A waiter that is dropped (task abort) while parked must not leave
    // `blocked` stuck: the waiter count tracks live parkers only.
    let (sender, _receiver) = new(CreditSpec {
        initial: 1,
        more_after: 5,
    });
    sender.send(|| async {}).await; // consume the single initial credit
    let sender = Arc::new(sender);
    let s = Arc::clone(&sender);
    let parked = tokio::spawn(async move { s.send_checked(|| async {}).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(sender.is_blocked(), "waiter parks on exhausted credit");
    parked.abort();
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;
    assert!(
        !sender.is_blocked(),
        "dropping the only parked waiter clears blocked"
    );
}

#[tokio::test(start_paused = true)]
async fn blocked_tracks_live_waiters_not_first_arrival() {
    // Two parked waiters: dropping one keeps `blocked` true; dropping both
    // clears it. A sticky bool would fail the first assertion direction.
    let (sender, _receiver) = new(CreditSpec {
        initial: 1,
        more_after: 5,
    });
    sender.send(|| async {}).await;
    let sender = Arc::new(sender);
    let (s1, s2) = (Arc::clone(&sender), Arc::clone(&sender));
    let first = tokio::spawn(async move { s1.send_checked(|| async {}).await });
    let second = tokio::spawn(async move { s2.send_checked(|| async {}).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(sender.is_blocked(), "two waiters park");
    first.abort();
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;
    assert!(
        sender.is_blocked(),
        "one live waiter still parks: blocked stays true"
    );
    second.abort();
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;
    assert!(!sender.is_blocked(), "no live waiters: blocked clears");
}
