//! Private storage trait plus the single bounded close-wakes-waiters queue.
//!
//! `Queue` (FIFO) and `PriorityQueue` (priority-ordered) share exactly
//! one blocking discipline — the [`crate::close::CloseWaker`] close/wake core
//! with register-before-lock anti-missed-wakeup ordering. Only the ordering
//! differs, so the queue is parameterized over storage while the shutdown
//! stays caller-side (`Notify` plus `Queue::close` for the FIFO pool,
//! sticky `watch` for the priority pool; see `pool::common`).

use std::collections::VecDeque;
use std::sync::Mutex;

use std::num::NonZeroUsize;

use crate::close::{CloseWaker, WaitChannel};
use crate::pool::{CapacityError, PoolError};
use common_core::sync::lock;

/// Ordering backend for [`BoundedCloseQueue`]. Implemented once by FIFO
/// storage and once by priority storage; the blocking shell never branches
/// on which one it holds.
pub(crate) trait QueueStorage<T>: Send {
    /// Insert `item` (FIFO ignores `priority`; priority storage orders by it).
    fn push(&mut self, item: T, priority: i32);
    /// Remove the next item in this storage's order.
    fn pop(&mut self) -> Option<T>;
    /// Number of buffered items.
    fn len(&self) -> usize;
    /// Whether any item is buffered.
    fn is_empty(&self) -> bool;
}

/// FIFO backing store: priority is ignored, order is push order.
pub(crate) struct FifoStorage<T> {
    items: VecDeque<T>,
}

impl<T> Default for FifoStorage<T> {
    fn default() -> Self {
        Self {
            items: VecDeque::new(),
        }
    }
}

impl<T: Send> QueueStorage<T> for FifoStorage<T> {
    fn push(&mut self, item: T, _priority: i32) {
        self.items.push_back(item);
    }

    fn pop(&mut self) -> Option<T> {
        self.items.pop_front()
    }

    fn len(&self) -> usize {
        self.items.len()
    }

    fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// The single bounded close-wakes-waiters queue shell.
///
/// Thin wrappers (`Queue`, `PriorityQueue`) own the public names and
/// delegate here so push/wait/pop/close bodies exist exactly once. Shutdown
/// stays caller-side: FIFO pools combine `close` with `Notify`, priority
/// pools with the sticky `watch` in `pool::common`.
pub(crate) struct BoundedCloseQueue<T, S> {
    inner: Mutex<S>,
    capacity: usize,
    waker: CloseWaker,
    _marker: std::marker::PhantomData<fn() -> T>,
}

impl<T: Send + 'static, S: QueueStorage<T> + Default + Send> BoundedCloseQueue<T, S> {
    pub(crate) fn new(capacity: usize, kind: &'static str) -> Result<Self, CapacityError> {
        let capacity = NonZeroUsize::new(capacity)
            .ok_or(CapacityError {
                what: kind,
                got: capacity,
            })?
            .get();
        Ok(Self {
            inner: Mutex::new(S::default()),
            capacity,
            waker: CloseWaker::new(),
            _marker: std::marker::PhantomData,
        })
    }

    pub(crate) fn push(&self, item: T, priority: i32) -> Result<(), PoolError> {
        if self.waker.is_closed() {
            return Err(PoolError::Closed);
        }
        let mut inner = lock(&self.inner);
        if self.waker.is_closed() {
            return Err(PoolError::Closed);
        }
        if inner.len() >= self.capacity {
            return Err(PoolError::Full);
        }
        inner.push(item, priority);
        self.waker.wake_item();
        Ok(())
    }

    pub(crate) async fn push_wait(&self, item: T, priority: i32) -> Result<(), PoolError> {
        let mut item = Some((item, priority));
        loop {
            if self.waker.is_closed() {
                return Err(PoolError::Closed);
            }
            {
                let mut inner = lock(&self.inner);
                if self.waker.is_closed() {
                    return Err(PoolError::Closed);
                }
                if inner.len() < self.capacity {
                    // `item` is `Some` until exactly one successful handoff;
                    // the loop returns right after, so a second `take` here
                    // would mean the loop continued past a handoff.
                    let (item, priority) = item.take().expect("push_wait handoff ran twice");
                    inner.push(item, priority);
                    self.waker.wake_item();
                    return Ok(());
                }
            }
            let capacity = self.capacity;
            self.waker
                .wait_while(WaitChannel::Space, &self.inner, |inner| {
                    inner.len() >= capacity && !self.waker.is_closed()
                })
                .await;
        }
    }

    pub(crate) async fn pop(&self) -> Option<T> {
        loop {
            {
                let mut inner = lock(&self.inner);
                if let Some(item) = inner.pop() {
                    self.waker.wake_space();
                    return Some(item);
                }
                if self.waker.is_closed() {
                    return None;
                }
            }
            self.waker
                .wait_while(WaitChannel::Items, &self.inner, |inner| {
                    inner.is_empty() && !self.waker.is_closed()
                })
                .await;
        }
    }

    pub(crate) fn close(&self) {
        self.waker.close();
    }

    /// Atomically close and empty the queue under one lock hold.
    ///
    /// The close flag flips while the storage mutex is held, so every
    /// `push` linearizes either before (drained here) or after (sees
    /// closed) — no item strands in a dead queue.
    pub(crate) fn close_and_drain(&self) -> Vec<T> {
        let mut inner = lock(&self.inner);
        self.waker.close();
        let mut out = Vec::with_capacity(inner.len());
        while let Some(item) = inner.pop() {
            out.push(item);
        }
        out
    }

    pub(crate) fn len(&self) -> usize {
        lock(&self.inner).len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
