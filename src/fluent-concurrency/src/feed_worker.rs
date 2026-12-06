//! `CreditedFeedWorker<Item>` — a credit-gated, bounded background feed worker.
//!
//! The shape was extracted from the router's `LedgerTierWorker`
//! (`src/router/src/ledger/tiering.rs`): a bounded `mpsc` feed of items, a
//! [`CreditFlow`] pair gating the async producer path, a JoinSet window bounding
//! concurrent handler invocations, and a drain loop that batches incoming
//! items and runs the shared handler per item. The consumer supplies only the
//! per-item `handler`; the primitive owns the feed, the credit gate, the
//! concurrency bound, and the drain-loop mechanics.
//!
//! **Load-bearing constants.** The default [`FeedConfig`] values and the
//! credit-release timing — a [`CreditReceiver::recv`] fires only *after* the
//! handler completes, never after enqueue — match `LedgerTierWorker`'s current
//! behavior exactly. Do not adjust them without changing every consumer's
//! behavior.
//!
//! Consumers:
//! - `LedgerTierWorker` (the original shape this primitive was extracted from,
//!   migrated onto it as the first consumer).
//! - the router's `overlay_worker` (the `arc_ready` annotation overlays).
//!
//! [`CreditFlow`]: crate::flow

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common_core::sync::lock;
use fluent_wvr::WvrRuntime;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::flow::{self, CreditReceiver, CreditSender, CreditSpec};

/// Configuration for a [`CreditedFeedWorker`]. Defaults mirror
/// `LedgerTierWorker`'s `TierConfig` (load-bearing — do not drift).
#[derive(Debug, Clone)]
pub struct FeedConfig {
    /// Capacity of the pending-item feed (`mpsc` bound). Default 1024.
    pub queue_capacity: usize,
    /// Credit granted to the feed's producer up front: the max outstanding
    /// items the async (`enqueue_with_credit`) path may have in flight before
    /// it blocks. Default 256.
    pub credit_limit: usize,
    /// How many processed items the consumer waits for before bumping credit
    /// back to the producer (`CreditSpec.more_after`). Default 8.
    pub credit_more_after: usize,
    /// Max concurrent handler invocations (JoinSet window). Default 8.
    pub max_concurrent: usize,
    /// Max items drained per batch. Default 8.
    pub batch_size: usize,
    /// Poll interval (ms) before giving up on filling a batch. Default 100.
    pub poll_interval_ms: u64,
}

impl FeedConfig {
    /// Refuse degenerate sizing before any channel is created.
    ///
    /// Every bound feeds a loop or a channel that a zero would stall:
    /// `queue_capacity` (channel slots), `credit_limit` (initial sender
    /// budget — zero blocks the first send forever), `credit_more_after`
    /// (refill threshold — zero divides the credit protocol),
    /// `max_concurrent` (JoinSet window — zero never drains),
    /// `batch_size` (drain batch — zero never advances).
    /// `poll_interval_ms` may be zero (it just polls without waiting).
    pub fn validate(&self) -> Result<(), crate::pool::CapacityError> {
        for (what, got) in [
            ("feed queue", self.queue_capacity),
            ("feed credit", self.credit_limit),
            ("feed credit refill", self.credit_more_after),
            ("feed concurrency", self.max_concurrent),
            ("feed batch", self.batch_size),
        ] {
            if got == 0 {
                return Err(crate::pool::CapacityError { what, got });
            }
        }
        if self.credit_more_after > self.credit_limit {
            return Err(crate::pool::CapacityError {
                what: "feed credit refill exceeds credit limit",
                got: self.credit_more_after,
            });
        }
        Ok(())
    }
}

impl Default for FeedConfig {
    fn default() -> Self {
        Self {
            queue_capacity: 1024,
            credit_limit: 256,
            credit_more_after: 8,
            max_concurrent: 8,
            batch_size: 8,
            poll_interval_ms: 100,
        }
    }
}

/// Errors produced by a [`CreditedFeedWorker`].
#[derive(Debug, thiserror::Error)]
pub enum FeedError {
    /// The feed is closed (drained) and no longer accepts items.
    #[error("feed closed")]
    FeedClosed,
}

/// One queued item plus its credit provenance. The flag travels WITH the
/// item through the channel (never a side counter), so `process_batch` can
/// return credit exactly for credit-acquired items no matter how the
/// enqueue paths interleave. Stays crate-private: external producers send
/// plain `Item`s through [`FeedSender`], which wraps them as non-credit.
#[derive(Debug)]
struct FeedItem<Item> {
    item: Item,
    credited: bool,
}

impl<Item> FeedItem<Item> {
    fn plain(item: Item) -> Self {
        Self {
            item,
            credited: false,
        }
    }

    fn credited(item: Item) -> Self {
        Self {
            item,
            credited: true,
        }
    }
}

/// Public producer handle for a [`CreditedFeedWorker`]: sends plain `Item`s
/// (always non-credit — the credit-gated path is `enqueue_with_credit` on
/// the worker itself). Keeps the channel envelope opaque so external
/// producers never name it.
#[derive(Debug)]
pub struct FeedSender<Item> {
    inner: mpsc::Sender<FeedItem<Item>>,
}

impl<Item> Clone for FeedSender<Item> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<Item> FeedSender<Item> {
    /// Non-blocking send of a plain (non-credit) item. `Full`/`Closed`
    /// return the item, matching the channel's contract.
    pub fn try_send(&self, item: Item) -> Result<(), mpsc::error::TrySendError<Item>> {
        self.inner
            .try_send(FeedItem::plain(item))
            .map_err(|e| match e {
                mpsc::error::TrySendError::Full(feed) => mpsc::error::TrySendError::Full(feed.item),
                mpsc::error::TrySendError::Closed(feed) => {
                    mpsc::error::TrySendError::Closed(feed.item)
                }
            })
    }

    /// Backpressure send of a plain (non-credit) item.
    pub async fn send(&self, item: Item) -> Result<(), mpsc::error::SendError<Item>> {
        self.inner
            .send(FeedItem::plain(item))
            .await
            .map_err(|e| mpsc::error::SendError(e.0.item))
    }

    /// Whether the feed is closed.
    pub fn is_closed(&self) -> bool {
        self.inner.is_closed()
    }
}

/// Type-erased per-item handler: an owned boxed future per item, never a
/// borrow of the worker.
type Handler<Item> = Arc<dyn Fn(Item) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// Releases one credit token when the handler finishes — normal return
/// and unwind alike — so a panicking handler never strands the producer.
/// Constructed only for credit-acquired items; plain items never touch the
/// ledger.
struct CreditRelease {
    receiver: Arc<CreditReceiver>,
}

impl Drop for CreditRelease {
    fn drop(&mut self) {
        self.receiver.recv();
    }
}

/// A credit-gated, bounded background feed worker.
///
/// A bounded `mpsc` feed accepts items from producers; the background loop
/// spawned by [`Self::start`] drains it in batches and runs the shared handler
/// with JoinSet-windowed concurrency (`max_concurrent`). The async producer path
/// ([`Self::enqueue_with_credit`]) is gated by a credit flow so a burst of
/// producers cannot grow the feed without bound; the sync path ([`Self::enqueue`])
/// uses the bounded channel's non-blocking `try_send` and skips when the feed
/// is full. [`Self::drain`] stops accepting new items and lets queued items
/// complete.
pub struct CreditedFeedWorker<Item: Send + 'static> {
    runtime: Arc<dyn WvrRuntime>,
    config: FeedConfig,
    handler: Handler<Item>,
    sender: Mutex<Option<FeedSender<Item>>>,
    receiver: Mutex<Option<mpsc::Receiver<FeedItem<Item>>>>,
    credit: CreditSender,
    credit_receiver: Arc<CreditReceiver>,
    draining: AtomicBool,
    /// Items skipped by the lossy `enqueue` path (full or closed). The
    /// credit-gated `enqueue_with_credit` path never increments this;
    /// stragglers there block instead of dropping.
    dropped: AtomicU64,
}

impl<Item: Send + Sync + 'static> CreditedFeedWorker<Item> {
    /// Construct a feed worker. The `handler` is invoked for every item
    /// drained from the feed, with at most `max_concurrent` handlers in
    /// flight (JoinSet window); its completion releases the producer's
    /// credit token (never before).
    ///
    /// Panics on a zero `queue_capacity`: the bounded channel would never
    /// carry an item, stalling producers at creation time instead.
    /// Prefer [`try_new`](Self::try_new) when the capacity comes from
    /// configuration or arithmetic rather than a literal.
    #[allow(clippy::needless_pass_by_value)]
    pub fn new<F, Fut>(runtime: Arc<dyn WvrRuntime>, config: FeedConfig, handler: F) -> Self
    where
        F: Fn(Item) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        Self::try_new(runtime, config, handler).unwrap_or_else(|refused| panic!("{refused}"))
    }

    /// Fallible form of [`new`](Self::new): zero `queue_capacity` is a typed
    /// [`CapacityError`](crate::pool::CapacityError), never a stalled producer.
    #[allow(clippy::needless_pass_by_value)]
    pub fn try_new<F, Fut>(
        runtime: Arc<dyn WvrRuntime>,
        config: FeedConfig,
        handler: F,
    ) -> Result<Self, crate::pool::CapacityError>
    where
        F: Fn(Item) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        config.validate()?;
        let handler: Handler<Item> = Arc::new(move |item| Box::pin(handler(item)));
        let (sender, receiver) = mpsc::channel(config.queue_capacity);
        let (credit, credit_receiver) = flow::try_new(CreditSpec {
            initial: config.credit_limit,
            more_after: config.credit_more_after,
        })?;
        Ok(Self {
            runtime,
            config,
            handler,
            sender: Mutex::new(Some(FeedSender { inner: sender })),
            receiver: Mutex::new(Some(receiver)),
            credit,
            credit_receiver: Arc::new(credit_receiver),
            draining: AtomicBool::new(false),
            dropped: AtomicU64::new(0),
        })
    }

    /// The feed's sender; attach it to a producer (e.g. a store's write path)
    /// with the store's event-setter. Cloned, so the caller owns an
    /// independent send handle. Plain items only (non-credit).
    ///
    /// Panics after [`drain`](Self::drain): the channel is gone and there is
    /// no sender to hand out. Prefer [`try_sender`](Self::try_sender) when
    /// the drain state is data-dependent rather than a programming error.
    pub fn sender(&self) -> FeedSender<Item> {
        self.try_sender()
            .expect("CreditedFeedWorker::sender called after drain")
    }

    /// Fallible form of [`sender`](Self::sender): `None` after
    /// [`drain`](Self::drain), never a panic.
    pub fn try_sender(&self) -> Option<FeedSender<Item>> {
        lock(&self.sender).clone()
    }

    /// Enqueue an item non-blocking. On a full feed it skips with a debug log
    /// — the credit-gated `enqueue_with_credit` path and the next boot
    /// backfill cover the stragglers. No-op after [`Self::drain`].
    /// Loss is observable via [`Self::dropped_count`]; use
    /// [`Self::try_enqueue`] to observe it per call or
    /// [`Self::enqueue_wait`] for backpressure instead of loss.
    pub fn enqueue(&self, item: Item) {
        if self.try_enqueue(item).is_err() {
            // Counted inside `try_enqueue`; log shape preserved.
        }
    }

    /// Non-blocking enqueue with per-call loss signal: `Ok(())` when the
    /// item entered the feed, `Err(item)` when it was skipped (full or
    /// closed). Skips increment [`Self::dropped_count`].
    pub fn try_enqueue(&self, item: Item) -> Result<(), Item> {
        let sender = lock(&self.sender);
        let Some(sender) = sender.as_ref() else {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(
                target: "fluent_concurrency.feed",
                "feed closed - skipping enqueue",
            );
            return Err(item);
        };
        match sender.try_send(item) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(item)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                tracing::debug!(
                    target: "fluent_concurrency.feed",
                    "feed full - skipping enqueue",
                );
                Err(item)
            }
            Err(mpsc::error::TrySendError::Closed(item)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(
                    target: "fluent_concurrency.feed",
                    "feed closed - skipping enqueue",
                );
                Err(item)
            }
        }
    }

    /// Backpressure enqueue (no credit gate): waits for feed capacity.
    /// Never drops; `Err(FeedError::FeedClosed)` when drained.
    pub async fn enqueue_wait(&self, item: Item) -> Result<(), FeedError> {
        let sender = lock(&self.sender).clone().ok_or(FeedError::FeedClosed)?;
        sender.send(item).await.map_err(|_| FeedError::FeedClosed)
    }

    /// Items skipped by the lossy [`Self::enqueue`]/[`Self::try_enqueue`]
    /// path (full or closed). Never incremented by `enqueue_with_credit`
    /// or `enqueue_wait`, which block instead of dropping.
    #[must_use]
    pub fn dropped_count(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Enqueue an item with chain backpressure: acquires a credit token
    /// (blocking while exhausted) before forwarding the item, so a burst of
    /// producers cannot grow the feed without bound. The consumer releases the
    /// token via the receiver's `recv()` after processing each item.
    ///
    /// `Err(FeedError::FeedClosed)` when the feed is closed (drained).
    pub async fn enqueue_with_credit(&self, item: Item) -> Result<(), FeedError> {
        let sender = lock(&self.sender).clone().ok_or(FeedError::FeedClosed)?;
        let permit = self
            .credit
            .acquire_checked()
            .await
            .map_err(|_| FeedError::FeedClosed)?;
        let outcome = sender
            .inner
            .send(FeedItem::credited(item))
            .await
            .map_err(|_| FeedError::FeedClosed);
        if outcome.is_ok() {
            permit.commit();
        }
        outcome
    }

    /// Whether the credit-gated producer is currently blocked waiting for a
    /// credit bump (i.e. the feed is saturated and the consumer has not yet
    /// processed enough items).
    #[must_use]
    pub fn is_blocked(&self) -> bool {
        self.credit.is_blocked()
    }

    /// Current credit balance (observability for tests and tuning).
    #[must_use]
    pub fn current_credit(&self) -> isize {
        self.credit.current_credit()
    }

    /// Enqueue every item produced by `source` (e.g. a boot backfill scan),
    /// each through the same non-blocking [`Self::enqueue`] path — so a large
    /// source is bounded by the feed capacity, never unbounded growth.
    pub fn backfill(&self, mut source: impl FnMut() -> Vec<Item>) {
        for item in source() {
            self.enqueue(item);
        }
    }

    /// Start the background drain loop, returning its join handle (the caller
    /// holds it so the worker lives for the process lifetime). Spawned through
    /// the injected `WvrRuntime` — no ambient `tokio::spawn`. Must be called at
    /// most once: a second call panics. Prefer [`try_start`](Self::try_start)
    /// when double-start is data-dependent rather than a programming error.
    pub fn start(self: &Arc<Self>) -> JoinHandle<()> {
        self.try_start()
            .expect("CreditedFeedWorker::start must be called at most once")
    }

    /// Fallible form of [`start`](Self::start): `None` when the worker was
    /// already started (or drained past the point of handoff), never a panic.
    pub fn try_start(self: &Arc<Self>) -> Option<JoinHandle<()>> {
        let receiver = lock(&self.receiver).take()?;
        let this = Arc::clone(self);
        let runtime = Arc::clone(&this.runtime);
        // Ferry the ambient capability set into the background loop: spawn
        // boundaries do not inherit task-locals, so without this the loop
        // (and every handler) would always see an empty set. `process_batch`
        // re-captures per batch so handlers observe the starter's caps.
        let caps = fluent_wvr::capability::CURRENT_CAPS
            .try_with(Clone::clone)
            .unwrap_or_default();
        Some(runtime.spawn(Box::pin(async move {
            fluent_wvr::capability::CURRENT_CAPS
                .scope(caps, this.run(receiver))
                .await;
        })))
    }

    /// Graceful shutdown: stop accepting new items and let queued items
    /// complete. After this the background loop processes whatever remains in
    /// the feed and exits; the caller awaits the `JoinHandle` from
    /// [`Self::start`] for completion. Also closes the credit flow so
    /// producers parked in `enqueue_with_credit` wake promptly with
    /// `FeedClosed` instead of stranding on a bump that will never come.
    pub fn drain(&self) {
        lock(&self.sender).take();
        self.credit.close();
        self.draining.store(true, Ordering::SeqCst);
    }

    async fn run(self: Arc<Self>, mut receiver: mpsc::Receiver<FeedItem<Item>>) {
        loop {
            // Draining: process whatever remains in the feed, then exit.
            if self.draining.load(Ordering::SeqCst) {
                let mut batch = Vec::new();
                while let Ok(item) = receiver.try_recv() {
                    batch.push(item);
                }
                if batch.is_empty() {
                    break;
                }
                self.process_batch(batch).await;
                continue;
            }

            // Wait for the first item, then drain up to batch_size.
            let Some(first) = receiver.recv().await else {
                break; // channel closed
            };
            let mut batch = vec![first];
            let mut timer = self
                .runtime
                .sleep(Duration::from_millis(self.config.poll_interval_ms));
            while batch.len() < self.config.batch_size {
                tokio::select! {
                    item = receiver.recv() => match item {
                        Some(id) => batch.push(id),
                        None => break,
                    },
                    () = &mut timer => break,
                }
            }
            self.process_batch(batch).await;
        }
    }

    async fn process_batch(&self, batch: Vec<FeedItem<Item>>) {
        // JoinSet-windowed concurrency (max_concurrent): the window below
        // already bounds in-flight handlers, so no second gate. The release
        // guard is built only for credit-acquired items, so each of those
        // completions releases exactly one token (unwind included) while
        // plain items never touch the ledger — mixed enqueue paths cannot
        // inflate credit. Handlers run under the ambient capability set
        // captured here, so gated I/O inside a handler sees the caller's caps.
        let caps = fluent_wvr::capability::CURRENT_CAPS
            .try_with(Clone::clone)
            .unwrap_or_default();
        let mut set = tokio::task::JoinSet::new();
        for feed in batch {
            let handler = Arc::clone(&self.handler);
            let caps = caps.clone();
            let receiver = Arc::clone(&self.credit_receiver);
            let FeedItem { item, credited } = feed;
            set.spawn(async move {
                let _release = credited.then(|| CreditRelease { receiver });
                fluent_wvr::capability::CURRENT_CAPS
                    .scope(caps, handler(item))
                    .await;
            });
            while set.len() >= self.config.max_concurrent {
                let _ = set.join_next().await;
            }
        }
        while set.join_next().await.is_some() {}
    }
}

#[cfg(test)]
#[path = "../tests/feed_worker.rs"]
mod tests;
