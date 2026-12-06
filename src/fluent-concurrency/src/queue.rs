//! Priority ordering plus the async priority shell.
//!
//! `PriorityOrder` is the sync ordering (no I/O, `&mut self`); the async
//! close-aware shell is `PriorityQueue` (import it as `pool::PriorityQueue`).
//! Both async shells (`pool::Queue`, `pool::PriorityQueue`) share the
//! `queue_core::BoundedCloseQueue` blocking discipline.

use std::collections::{BTreeMap, VecDeque};

use crate::pool::{CapacityError, PoolError};
use crate::queue_core::{BoundedCloseQueue, QueueStorage};

/// Sync priority ordering: O(1) fast path for priority-0 items plus a
/// `BTreeMap`-backed ordered queue for non-zero priorities.
pub struct PriorityOrder<T> {
    simple: VecDeque<T>,
    prioritized: BTreeMap<i32, VecDeque<T>>,
    count: usize,
}

impl<T> PriorityOrder<T> {
    /// Creates a new empty priority queue.
    pub fn new() -> Self {
        Self {
            simple: VecDeque::new(),
            prioritized: BTreeMap::new(),
            count: 0,
        }
    }

    /// Pushes an item with the given priority.
    /// Priority 0 items are stored in a FIFO fast-path queue.
    /// Non-zero priorities are stored in a `BTreeMap` ordered by priority.
    pub fn push(&mut self, item: T, priority: i32) {
        self.count += 1;
        if priority == 0 {
            self.simple.push_back(item);
        } else {
            self.prioritized
                .entry(priority)
                .or_default()
                .push_back(item);
        }
    }

    /// Pops the highest-priority item, maintaining FIFO within each priority level.
    /// Higher positive priorities are popped first; priority-0 items are next;
    /// negative priorities are popped last.
    pub fn pop(&mut self) -> Option<T> {
        self.pop_entry().map(|(item, _)| item)
    }

    /// Shared ordering helper: which bucket holds the next item.
    fn pick_bucket(&self) -> Pick {
        let top = self.prioritized.last_key_value().map(|(&key, _)| key);
        match top {
            Some(key) if key > 0 => Pick::Positive(key),
            _ => {
                if !self.simple.is_empty() {
                    return Pick::Simple;
                }
                match top {
                    Some(key) => Pick::Negative(key),
                    None => Pick::Empty,
                }
            }
        }
    }

    #[allow(clippy::redundant_closure_for_method_calls)]
    fn pop_entry(&mut self) -> Option<(T, i32)> {
        match self.pick_bucket() {
            Pick::Positive(key) | Pick::Negative(key) => {
                let item = match self.prioritized.entry(key) {
                    std::collections::btree_map::Entry::Occupied(mut slot) => {
                        let item = slot.get_mut().pop_front();
                        if slot.get().is_empty() {
                            slot.remove();
                        }
                        item
                    }
                    // Unreachable: `key` came from this map with no
                    // mutation in between. Graceful `None` preserves the
                    // old defensive behavior rather than panicking.
                    std::collections::btree_map::Entry::Vacant(_) => None,
                };
                if item.is_some() {
                    self.count -= 1;
                }
                item.map(|v| (v, key))
            }
            Pick::Simple => {
                let item = self.simple.pop_front();
                if item.is_some() {
                    self.count -= 1;
                }
                item.map(|v| (v, 0))
            }
            Pick::Empty => None,
        }
    }

    fn peek_entry(&self) -> Option<(&T, i32)> {
        match self.pick_bucket() {
            Pick::Positive(key) | Pick::Negative(key) => self
                .prioritized
                .get(&key)
                .and_then(|q| q.front().map(|v| (v, key))),
            Pick::Simple => self.simple.front().map(|v| (v, 0)),
            Pick::Empty => None,
        }
    }
}

enum Pick {
    Positive(i32),
    Simple,
    Negative(i32),
    Empty,
}

impl<T> PriorityOrder<T> {
    /// Returns the total number of items across all priority levels in O(1).
    pub fn len(&self) -> usize {
        self.count
    }

    /// Returns true if the queue contains no items.
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Returns a reference to the highest-priority item without removing it.
    pub fn peek(&self) -> Option<(&T, i32)> {
        self.peek_entry()
    }

    /// Converts the queue into an iterator, consuming it.
    /// Items are yielded in priority order (highest first): repeated `pop`,
    /// so the sequence is exactly the pop order (no separate sort pass and
    /// no extra allocation beyond the output).
    pub fn into_iter(mut self) -> impl Iterator<Item = (i32, T)> {
        let mut items = Vec::with_capacity(self.count);
        while let Some((item, prio)) = self.pop_entry() {
            items.push((prio, item));
        }
        items.into_iter()
    }

    /// Removes all items from the queue, returning them in priority order
    /// (repeated `pop`: exactly the pop order, no separate sort pass).
    pub fn drain(&mut self) -> impl Iterator<Item = (i32, T)> + '_ {
        let mut items = Vec::with_capacity(self.count);
        while let Some((item, prio)) = self.pop_entry() {
            items.push((prio, item));
        }
        items.into_iter()
    }
}

impl<T> Default for PriorityOrder<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// Storage adapter: the shared bounded shell orders through the single
/// [`PriorityOrder`] implementation above, never a second ordering.
struct PriorityAdapter<T> {
    inner: PriorityOrder<T>,
}

impl<T> Default for PriorityAdapter<T> {
    fn default() -> Self {
        Self {
            inner: PriorityOrder::new(),
        }
    }
}

impl<T: Send> QueueStorage<T> for PriorityAdapter<T> {
    fn push(&mut self, item: T, priority: i32) {
        self.inner.push(item, priority);
    }

    fn pop(&mut self) -> Option<T> {
        self.inner.pop()
    }

    fn len(&self) -> usize {
        self.inner.len()
    }

    fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }
}

/// A bounded, concurrent priority queue with close-wakes-waiters semantics.
///
/// Thin wrapper over the shared `BoundedCloseQueue` shell parameterized by
/// the priority adapter: same close-wakes-waiters behavior as
/// `crate::pool::Queue`, same [`PriorityOrder`] ordering (descending, FIFO
/// within priority, priority-zero fast path). Ordering, capacity errors, and
/// wake semantics are unchanged.
pub struct PriorityQueue<T> {
    inner: BoundedCloseQueue<T, PriorityAdapter<T>>,
}

impl<T: Send + 'static> PriorityQueue<T> {
    /// Creates a new bounded priority queue with the given capacity.
    ///
    /// Refuses zero capacity: a zero-slot queue could never hand an item
    /// from a blocked `push_wait` to a `pop`, hanging both sides.
    pub fn new(capacity: usize) -> Result<Self, CapacityError> {
        Ok(Self {
            inner: BoundedCloseQueue::new(capacity, "priority queue")?,
        })
    }

    /// Pushes an item with the given priority. Returns `Err(Full)` if at
    /// capacity, `Err(Closed)` if closed. Synchronous fast path.
    pub fn push(&self, item: T, priority: i32) -> Result<(), PoolError> {
        self.inner.push(item, priority)
    }

    /// Pushes an item, waiting if the queue is at capacity.
    /// Returns `Err(Closed)` if the queue is closed before space becomes available.
    pub async fn push_wait(&self, item: T, priority: i32) -> Result<(), PoolError> {
        self.inner.push_wait(item, priority).await
    }

    /// Pops the highest-priority item, awaiting if empty. Returns `None`
    /// when closed and empty. Frees a blocked `push_wait` submitter on pop.
    pub async fn pop(&self) -> Option<T> {
        self.inner.pop().await
    }

    /// Closes the queue, waking all waiters. Subsequent `pop`s return `None`.
    pub fn close(&self) {
        self.inner.close();
    }

    /// Returns the number of items currently queued.
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// Returns true if the queue holds no items.
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }
}

/// Pre-rename alias: `pool::PriorityQueue` is the canonical path now.
#[deprecated(note = "use pool::PriorityQueue")]
pub type BoundedPriorityQueue<T> = PriorityQueue<T>;
