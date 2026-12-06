//! Async get-or-compute cache with singleflight miss coalescing.
//!
//! The async twin of `common_core::cache::LoadCache`: bounded LRU plus a
//! per-key election so simultaneous misses on one key run exactly one
//! `fut` while the rest wait on a `tokio::sync::Notify` slot and share its
//! success. Errors are never shared — each waiter falls back to its own
//! compute — and a cancelled leader wakes waiters into a fresh election.
//! Lives here (not `common-core`) because the rendezvous is
//! `tokio`-coupled; the sync `Condvar` version stays in `common-core`.

use std::borrow::Borrow;
use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use common_core::sync::lock;
use lru::LruCache;

/// One in-flight election shared by concurrent misses on a key.
struct Inflight {
    notify: tokio::sync::Notify,
    published: AtomicBool,
}

impl Inflight {
    fn new() -> Self {
        Self {
            notify: tokio::sync::Notify::new(),
            published: AtomicBool::new(false),
        }
    }
}

/// Outcome of one miss election: exactly one caller per key becomes the
/// leader; every other caller waits for the leader's terminal publication
/// and then re-checks its own store (values are never shared through the
/// election — an error or a cancelled leader just frees the next waiter to
/// run its own compute).
pub enum Election {
    /// This caller won: compute, then drop the guard (normal return, error,
    /// or cancel alike) to retire the election and wake waiters.
    Leader(FlightGuard),
    /// A leader retired (its guard dropped): re-check the store, then
    /// `elect` again if still missing.
    Waited,
}

/// The leader's side of one election. Dropping retires the entry (normal
/// return, error, and loader cancel alike) and wakes waiters so none
/// strands. Removal is conditional on identity: a successor election that
/// already replaced the entry is left alone. Type-erased over the key so
/// elections stay spawn-safe without bound leakage.
pub struct FlightGuard {
    retire: Option<Box<dyn FnOnce() + Send>>,
}

impl Drop for FlightGuard {
    fn drop(&mut self) {
        if let Some(retire) = self.retire.take() {
            retire();
        }
    }
}

/// Value-free miss-coalescing election: concurrent callers for one key
/// elect exactly one leader; the rest wait. No values live here — each
/// cache composes this with its own store (the single source of truth for
/// values, TTL, and invalidation), so election table and value table can
/// never desync.
pub struct Singleflight<K> {
    table: Arc<Mutex<HashMap<K, Arc<Inflight>>>>,
}

impl<K> Singleflight<K> {
    /// Empty election table.
    pub fn new() -> Self {
        Self {
            table: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

impl<K> Default for Singleflight<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K> Singleflight<K>
where
    K: Clone + Eq + Hash + Send + 'static,
{
    /// Elect a leader for `key`, or wait for the current leader to retire.
    ///
    /// The winner computes and drops its [`FlightGuard`]; every loser gets
    /// one [`Election::Waited`] after the leader retires and then re-checks
    /// its store before electing again. The guard owns its table handle, so
    /// elections are `'static` and spawn-safe.
    pub async fn elect(&self, key: K) -> Election {
        let shared = match lock(&self.table).entry(key.clone()) {
            std::collections::hash_map::Entry::Vacant(entry) => {
                let shared = Arc::new(Inflight::new());
                entry.insert(Arc::clone(&shared));
                // Retire on guard drop: terminal publication first (a waiter
                // cloning the slot afterwards observes `published` and
                // re-elects instead of parking on a fired notification),
                // then identity-checked removal (a successor's entry is left
                // alone), then wake — so every woken waiter observes removal.
                let table = Arc::clone(&self.table);
                let retire = move || {
                    shared.published.store(true, Ordering::Release);
                    {
                        let mut table = lock(&table);
                        if table
                            .get(&key)
                            .is_some_and(|current| Arc::ptr_eq(current, &shared))
                        {
                            table.remove(&key);
                        }
                    }
                    shared.notify.notify_waiters();
                };
                return Election::Leader(FlightGuard {
                    retire: Some(Box::new(retire)),
                });
            }
            std::collections::hash_map::Entry::Occupied(entry) => Arc::clone(entry.get()),
        };
        // Loser: arm the wait before checking publication (anti-missed
        // wakeup), then park until the leader retires. One wait per call —
        // the caller re-checks its store and re-elects afterwards.
        let notified = shared.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if shared.published.load(Ordering::Acquire) {
            return Election::Waited;
        }
        notified.await;
        Election::Waited
    }
}

/// Bounded async LRU cache with singleflight miss coalescing.
pub struct AsyncLoadCache<K, V, E> {
    inner: Mutex<LruCache<K, V>>,
    singleflight: Singleflight<K>,
    // `E` is only named in `get_or_compute`; hold it so the type has a
    // single owner for the error without a loader closure.
    _error: std::marker::PhantomData<E>,
}

impl<K, V, E> AsyncLoadCache<K, V, E>
where
    K: Clone + Eq + Hash + Send + 'static,
    V: Clone,
{
    /// Create a bounded cache holding up to `capacity` entries.
    pub fn try_new(capacity: usize) -> Result<Self, crate::pool::CapacityError> {
        let cap = std::num::NonZeroUsize::new(capacity).ok_or(crate::pool::CapacityError {
            what: "cache",
            got: capacity,
        })?;
        Ok(Self {
            inner: Mutex::new(LruCache::new(cap)),
            singleflight: Singleflight::new(),
            _error: std::marker::PhantomData,
        })
    }

    /// Look up `key` without computing. Returns a clone on hit.
    pub fn get<Q>(&self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        lock(&self.inner).get(key).cloned()
    }

    /// Insert `value` under `key`, replacing any existing entry.
    pub fn insert(&self, key: K, value: V) {
        lock(&self.inner).put(key, value);
    }

    /// Remove `key`, returning the evicted value if present.
    pub fn remove<Q>(&self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        lock(&self.inner).pop(key)
    }

    /// Look up `key`, running `compute` on a miss with singleflight
    /// coalescing. See the module docs for the election contract.
    pub async fn get_or_compute<Fut>(&self, key: K, compute: Fut) -> Result<V, E>
    where
        Fut: std::future::Future<Output = Result<V, E>> + Send,
    {
        self.get_or_compute_with(key, compute, |_| true).await
    }

    /// Look up `key`, running `compute` on a miss, caching only values the
    /// `admit` predicate accepts. Rejected values are usable once by this
    /// caller but never stored (e.g. degraded decisions).
    pub async fn get_or_compute_with<Fut>(
        &self,
        key: K,
        compute: Fut,
        admit: impl Fn(&V) -> bool,
    ) -> Result<V, E>
    where
        Fut: std::future::Future<Output = Result<V, E>> + Send,
    {
        self.get_or_compute_with_status(key, compute, admit)
            .await
            .map(|(value, _)| value)
    }

    /// Status-reporting singleflight: the flag is `true` when the value came
    /// from the cache or a coalesced singleflight leader, `false` when this
    /// caller's own `compute` future produced it. Elections run through the
    /// shared [`Singleflight`] core; the LRU stays the single value store.
    pub async fn get_or_compute_with_status<Fut>(
        &self,
        key: K,
        compute: Fut,
        admit: impl Fn(&V) -> bool,
    ) -> Result<(V, bool), E>
    where
        Fut: std::future::Future<Output = Result<V, E>> + Send,
    {
        loop {
            if let Some(hit) = self.get(&key) {
                return Ok((hit, true));
            }
            match self.singleflight.elect(key.clone()).await {
                Election::Waited => {}
                Election::Leader(_guard) => {
                    // A staggered arrival may have populated the cache
                    // between the outer miss and the election win: share it
                    // instead of recomputing. The guard retires on scope
                    // exit (value, error, or cancel alike).
                    if let Some(hit) = self.get(&key) {
                        return Ok((hit, true));
                    }
                    match compute.await {
                        Ok(value) => {
                            if admit(&value) {
                                self.insert(key, value.clone());
                            }
                            return Ok((value, false));
                        }
                        outcome => return outcome.map(|value| (value, false)),
                    }
                }
            }
        }
    }

    /// Number of entries currently held.
    pub fn len(&self) -> usize {
        lock(&self.inner).len()
    }

    /// `true` when the cache holds no entries.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The maximum number of entries before LRU eviction.
    pub fn capacity(&self) -> usize {
        lock(&self.inner).cap().get()
    }
}

#[cfg(test)]
#[path = "../tests/cache.rs"]
mod cache_tests;
