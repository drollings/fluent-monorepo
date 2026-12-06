//! Credit-based backpressure flow control with deferred credit support.
//! Mirrors RabbitMQ's `credit_flow` semantics: a sender has a credit budget,
//! the receiver periodically sends bumps when its counter reaches `more_after`.
//!
//! Note on locking: `CreditSender` guards its bump receiver with a
//! `tokio::sync::Mutex` (not `std::sync::Mutex` like `Queue` in
//! `pool::queue`) because the guard is held across `rx.recv().await` in
//! `send`. Do not "fix" it to `std::sync::Mutex` — the guard crossing an await
//! would make the future non-`Send` and the waker bookkeeping is justified
//! here.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering};

use tokio::sync::Mutex;
use tokio::sync::Notify;
use tokio::sync::mpsc;

/// Configuration for a credit flow pair.
#[derive(Debug, Clone)]
pub struct CreditSpec {
    pub initial: usize,
    pub more_after: usize,
}

impl CreditSpec {
    /// A zero refill can never release a parked sender (every bump would be
    /// zero), so it is a dead flow rather than a valid tuning. A zero
    /// initial credit is likewise dead: with no in-flight work to generate
    /// bumps, the first acquisition parks forever.
    pub fn validate(&self) -> Result<(), crate::pool::CapacityError> {
        if self.initial == 0 {
            return Err(crate::pool::CapacityError {
                what: "credit initial",
                got: 0,
            });
        }
        if self.more_after == 0 {
            return Err(crate::pool::CapacityError {
                what: "credit refill",
                got: 0,
            });
        }
        Ok(())
    }
}

/// Sends work items, consuming one credit per send.
/// Blocks when credit is exhausted until the receiver sends a bump.
pub struct CreditSender {
    credit: AtomicIsize,
    bump_rx: Mutex<mpsc::UnboundedReceiver<usize>>,
    /// Live parkers in `acquire_checked` (each holds a `BlockedGuard`).
    /// `is_blocked` reads this count, so a dropped waiter (task abort)
    /// clears instead of sticking, and concurrent waiters share it.
    blocked_waiters: AtomicUsize,
    /// Set by the receiver's drop (and by channel disconnect as a fallback):
    /// a closed flow issues no permit even when unconsumed credit remains.
    closed: Arc<AtomicBool>,
    /// Tripped on every credit increase. Parked waiters select on this
    /// alongside the bump message: credit can be available with no message
    /// pending and none coming (leftover from another waiter's bump with
    /// no jobs in flight), and parking on the message alone strands
    /// forever in that state. `notify_waiters` (not one) wakes every
    /// parker — one +4 bump must release up to four waiters, not one.
    credit_wake: Notify,
}

/// Receiver dropped: no further bumps will ever arrive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CreditClosed;

/// Credit token: refunds on drop unless committed.
pub struct CreditPermit<'a> {
    sender: &'a CreditSender,
    committed: bool,
}

impl CreditPermit<'_> {
    /// Keep the acquired credit instead of refunding it on drop.
    pub fn commit(mut self) {
        self.committed = true;
    }
}

impl Drop for CreditPermit<'_> {
    fn drop(&mut self) {
        if !self.committed {
            self.sender.credit.fetch_add(1, Ordering::AcqRel);
            self.sender.credit_wake.notify_waiters();
        }
    }
}

/// Park registration for one `acquire_checked` waiter: counts up on park,
/// counts down on drop — including task-abort drops — so `is_blocked`
/// tracks live waiters instead of sticking on cancellation.
struct BlockedGuard<'a> {
    sender: &'a CreditSender,
}

impl Drop for BlockedGuard<'_> {
    fn drop(&mut self) {
        self.sender.blocked_waiters.fetch_sub(1, Ordering::AcqRel);
    }
}

impl CreditSender {
    /// Non-blocking acquire: a permit iff credit is available now.
    pub fn try_acquire(&self) -> Option<CreditPermit<'_>> {
        self.reclaim();
        if self.closed.load(Ordering::Acquire) {
            return None;
        }
        loop {
            let current = self.credit.load(Ordering::Acquire);
            if current <= 0 {
                return None;
            }
            if self.closed.load(Ordering::Acquire) {
                return None;
            }
            if self
                .credit
                .compare_exchange_weak(current, current - 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Some(CreditPermit {
                    sender: self,
                    committed: false,
                });
            }
        }
    }

    /// Blocking acquire that fails closed when the receiver is gone,
    /// including when unconsumed credit remains.
    pub async fn acquire_checked(&self) -> Result<CreditPermit<'_>, CreditClosed> {
        self.reclaim();
        if self.closed.load(Ordering::Acquire) {
            return Err(CreditClosed);
        }
        loop {
            if self.closed.load(Ordering::Acquire) {
                return Err(CreditClosed);
            }
            let current = self.credit.load(Ordering::Acquire);
            if current > 0 {
                if self
                    .credit
                    .compare_exchange_weak(
                        current,
                        current - 1,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .is_ok()
                {
                    return Ok(CreditPermit {
                        sender: self,
                        committed: false,
                    });
                }
                continue;
            }
            self.blocked_waiters.fetch_add(1, Ordering::AcqRel);
            let _parked = BlockedGuard { sender: self };
            let woken = self.credit_wake.notified();
            tokio::pin!(woken);
            woken.as_mut().enable();
            if self.credit.load(Ordering::Acquire) > 0 {
                continue;
            }
            if self.closed.load(Ordering::Acquire) {
                return Err(CreditClosed);
            }
            let mut rx = self.bump_rx.lock().await;
            tokio::select! {
                res = rx.recv() => {
                    if let Some(amount) = res {
                        self.credit.fetch_add(amount as isize, Ordering::AcqRel);
                        self.credit_wake.notify_waiters();
                    } else {
                        self.closed.store(true, Ordering::Release);
                        self.credit_wake.notify_waiters();
                        return Err(CreditClosed);
                    }
                }
                () = &mut woken => {}
            }
        }
    }

    /// Non-blocking send: runs `op` once iff credit is available now,
    /// else returns `None` without parking. Pairs with [`send`](Self::send).
    pub async fn try_send<F, Fut, T>(&self, op: F) -> Option<T>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = T>,
    {
        let permit = self.try_acquire()?;
        let out = op().await;
        permit.commit();
        Some(out)
    }

    /// Fold returned credit sitting in the bump channel into the ledger.
    /// Non-blocking: a parked `send` owns the mutex while waiting and
    /// processes bumps through its own select, so skipping is safe — the
    /// parked waiter still observes every bump.
    pub(crate) fn reclaim(&self) {
        if let Ok(mut rx) = self.bump_rx.try_lock() {
            let mut reclaimed = 0usize;
            loop {
                match rx.try_recv() {
                    Ok(n) => reclaimed += n,
                    Err(mpsc::error::TryRecvError::Empty) => break,
                    Err(mpsc::error::TryRecvError::Disconnected) => {
                        self.closed.store(true, Ordering::Release);
                        self.credit_wake.notify_waiters();
                        break;
                    }
                }
            }
            if reclaimed > 0 {
                self.credit.fetch_add(reclaimed as isize, Ordering::AcqRel);
                self.credit_wake.notify_waiters();
            }
        }
    }

    /// Fallible send: a closed flow returns `CreditClosed` without running
    /// `op`, so no side effect can land after the consumer is gone.
    pub async fn send_checked<F, Fut, T>(&self, op: F) -> Result<T, CreditClosed>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = T>,
    {
        let permit = self.acquire_checked().await?;
        let out = op().await;
        permit.commit();
        Ok(out)
    }

    /// Legacy infallible send. Panics on a closed flow; prefer
    /// [`send_checked`](Self::send_checked) where closure is data-dependent.
    ///
    /// # Panics
    /// When the receiver has been dropped before credit was acquired.
    pub async fn send<F, Fut, T>(&self, op: F) -> T
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = T>,
    {
        self.send_checked(op)
            .await
            .unwrap_or_else(|_| panic!("credit flow closed"))
    }

    /// Returns whether any waiter is currently parked waiting for credit.
    pub fn is_blocked(&self) -> bool {
        self.blocked_waiters.load(Ordering::Acquire) > 0
    }

    /// Returns the current credit balance (may be negative if over-drafted).
    pub fn current_credit(&self) -> isize {
        self.credit.load(Ordering::Acquire)
    }

    /// Close the flow: parked `acquire_checked` waiters wake promptly with
    /// `CreditClosed` instead of parking until a bump that will never come.
    /// Idempotent; safe to call before the receiver is dropped.
    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.credit_wake.notify_waiters();
    }
}

/// Receives work notifications and sends credit bumps upstream.
pub struct CreditReceiver {
    spec: CreditSpec,
    counter: AtomicUsize,
    bump_tx: mpsc::UnboundedSender<usize>,
    closed: Arc<AtomicBool>,
}

impl Drop for CreditReceiver {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
    }
}

impl CreditReceiver {
    pub fn recv(&self) {
        // One ledger: each completion contributes exactly one unit to a
        // counter that resets atomically at the threshold, so concurrent
        // returns emit exactly one bump per `more_after` completions — no
        // inflation from racing refills, no loss from torn resets.
        loop {
            let current = self.counter.load(Ordering::Relaxed);
            let reset = current + 1 >= self.spec.more_after;
            if self
                .counter
                .compare_exchange_weak(
                    current,
                    if reset { 0 } else { current + 1 },
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                )
                .is_ok()
            {
                if reset {
                    let _ = self.bump_tx.send(self.spec.more_after);
                }
                return;
            }
        }
    }
}

/// Creates a new credit flow pair from a `CreditSpec`.
/// Returns `(sender, receiver)`.
///
/// # Panics
/// On a zero `more_after` (a flow that can never refill). Prefer
/// [`try_new`] when the spec comes from configuration.
pub fn new(spec: CreditSpec) -> (CreditSender, CreditReceiver) {
    try_new(spec).unwrap_or_else(|refused| panic!("{refused}"))
}

/// Fallible flow construction: a zero refill is a typed capacity refusal,
/// never a sender that parks forever.
pub fn try_new(
    spec: CreditSpec,
) -> Result<(CreditSender, CreditReceiver), crate::pool::CapacityError> {
    spec.validate()?;
    let closed = Arc::new(AtomicBool::new(false));
    let (bump_tx, bump_rx) = mpsc::unbounded_channel();
    Ok((
        CreditSender {
            credit: AtomicIsize::new(spec.initial as isize),
            bump_rx: Mutex::new(bump_rx),
            blocked_waiters: AtomicUsize::new(0),
            closed: Arc::clone(&closed),
            credit_wake: Notify::new(),
        },
        CreditReceiver {
            spec,
            counter: AtomicUsize::new(0),
            bump_tx,
            closed,
        },
    ))
}

/// One backpressure vocabulary for every bounded channel in this crate.
///
/// The four contracts differ on purpose and must never be silently converted:
/// `DropCounted` drops on `Full` (counted, item returned) and never blocks;
/// `FailFast` returns `Err(Full)` without blocking; `Wait` blocks until space;
/// `CreditGated` blocks on credit until the consumer releases it after
/// handler completion. Existing entry points are policy-explicit aliases:
/// `CreditedFeedWorker::enqueue` = `DropCounted`, `try_enqueue`/`Queue::push`
/// = `FailFast`, `enqueue_wait`/`push_wait`/`submit_with_backpressure` =
/// `Wait`, `enqueue_with_credit` = `CreditGated`. Thresholds
/// (`queue_capacity`, `credit_limit`, `more_after`) tune loss vs latency under
/// a no-silent-loss floor; they never flip the loss-vs-block decision.
#[derive(Debug, Clone)]
#[deprecated(
    note = "unused backpressure vocabulary; use the explicit pool entry points (`try_submit` fail-fast vs `submit` backpressure) instead"
)]
pub enum Backpressure {
    /// Lossy, counted: drop on `Full`, increment the drop counter.
    DropCounted,
    /// Fail fast: return `Err(Full)` without blocking.
    FailFast,
    /// Backpressure: wait for capacity, never drop.
    Wait,
    /// Credit-gated: block on credit, released after handler completion.
    CreditGated(CreditSpec),
}

#[allow(deprecated)]
impl Backpressure {
    /// Whether the policy may drop (`DropCounted` only). Task-value callers
    /// assert on this before choosing a path; confidence never selects it.
    #[must_use]
    pub fn is_lossy(&self) -> bool {
        matches!(self, Self::DropCounted)
    }
}

// The one bounded-channel mechanism: FIFO `pool::Queue`. `pool::PriorityQueue`
// is the priority-ordered adapter over the same `BoundedCloseQueue` shell,
// not a second mechanism. Pools and feeds are thin policy adapters over this.

#[cfg(test)]
#[path = "../tests/flow.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/backpressure_calibration.rs"]
mod backpressure_calibration_tests;
