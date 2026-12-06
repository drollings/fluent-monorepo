//! Bounded close-wakes-waiters queue (`Queue`), owned by the `pool` module
//! tree and re-exported through the `pool` facade.

use std::sync::Arc;

use super::traits::{CapacityError, PoolError};
use crate::queue_core::{BoundedCloseQueue, FifoStorage};

/// A bounded, concurrent, multi-producer/multi-consumer queue with
/// close-wakes-waiters semantics.
///
/// Thin wrapper over the shared `BoundedCloseQueue` shell parameterized by
/// FIFO storage: same close-wakes-waiters discipline as
/// `crate::queue::PriorityQueue`, FIFO order. The backing store is a
/// `std::sync::Mutex` — never held across an `.await` (every guard is scoped
/// so it drops before the future yields), so the async mutex's waker
/// bookkeeping would be pure overhead. Poisoned mutexes are recovered via
/// `crate::sync::lock` rather than panicking the caller.
///
/// # Examples
///
/// ```no_run
/// use fluent_concurrency::pool::Queue;
///
/// # async fn example() {
/// let q = Queue::new(10).expect("example capacity is nonzero");
/// q.push(42).unwrap();
/// q.push(99).unwrap();
/// q.close();
///
/// assert_eq!(q.pop().await, Some(42));
/// assert_eq!(q.pop().await, Some(99));
/// assert_eq!(q.pop().await, None); // closed + empty
/// # }
/// ```
pub struct Queue<T> {
    inner: Arc<BoundedCloseQueue<T, FifoStorage<T>>>,
}

impl<T: Send + 'static> Queue<T> {
    /// Creates a new bounded queue with the given capacity.
    ///
    /// Refuses zero capacity: a zero-slot queue could never hand an item
    /// from a blocked `push_wait` to a `pop`, hanging both sides.
    pub fn new(capacity: usize) -> Result<Self, CapacityError> {
        Ok(Self {
            inner: Arc::new(BoundedCloseQueue::new(capacity, "queue")?),
        })
    }

    /// Pushes an item into the queue. Returns `Err(Full)` if at capacity.
    ///
    /// The fast path is synchronous (never blocks).
    pub fn push(&self, item: T) -> Result<(), PoolError> {
        self.inner.push(item, 0)
    }

    /// Pushes an item, waiting if the queue is at capacity.
    /// Returns `Err(Closed)` if the queue is closed before space becomes available.
    pub async fn push_wait(&self, item: T) -> Result<(), PoolError> {
        self.inner.push_wait(item, 0).await
    }

    /// Pops an item from the queue, awaiting if empty. Returns `None` when closed.
    pub async fn pop(&self) -> Option<T> {
        self.inner.pop().await
    }

    /// Closes the queue, waking all waiters. Subsequent `pop`s return `None`.
    pub fn close(&self) {
        self.inner.close();
    }

    /// Atomically close and eject all buffered items under one lock hold.
    pub(crate) fn close_and_drain(&self) -> Vec<T> {
        self.inner.close_and_drain()
    }

    /// Number of buffered items (for shutdown accounting).
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// True when no items are buffered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }
}
