// ─── Load Cache ────────────────────────────────────────────────────────────
//! Selection: `LoadCache` for clone-cheap `V`, `ArcLoadCache` for large `V`
//! (embeddings, snapshots) to avoid `V::clone` on hit; async callers use
//! `fluent-concurrency` `AsyncLoadCache`; TTL rows use `fluent-db`
//! `SqliteTtlCache`; LLM wire bytes use `fluent-llm` `ResponseCache`.

use lru::LruCache;
use std::borrow::Borrow;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::hash::Hash;
use std::sync::{Arc, Condvar, Mutex};

use crate::sync::lock;

type LruLoadFn<K, V, E> = Box<dyn Fn(&K) -> Result<V, E> + Send + Sync>;

/// Outcome of one in-flight `load`.
///
/// Waiters share successes (`Ready`); on `Failed` they re-check the cache
/// and re-enter election (errors are never cached, so error sharing would
/// require an `E: Clone` bound the API does not impose). `Pending` with no
/// map entry means the loader vanished (panic path cleaned up); waiters
/// then re-check and re-elect as well.
enum SlotState<V> {
    Pending,
    Ready(Arc<V>),
    Failed,
}

/// Per-key rendezvous for coalescing concurrent misses.
struct Slot<V> {
    state: Mutex<SlotState<V>>,
    ready: Condvar,
}

impl<V> Slot<V> {
    fn new() -> Self {
        Self {
            state: Mutex::new(SlotState::Pending),
            ready: Condvar::new(),
        }
    }

    fn publish(&self, state: SlotState<V>) {
        *lock(&self.state) = state;
        self.ready.notify_all();
    }
}

/// Removes one in-flight entry (and wakes its waiters) on scope exit —
/// normal return and loader panic alike. Panic-safety matters: without
/// cleanup, waiters on a dead loader's slot would block forever, which is
/// strictly worse than the pre-change behavior (where a panicking loader
/// affected no other thread).
struct Retire<'m, K, V>
where
    K: Eq + Hash,
{
    inflight: &'m Mutex<HashMap<K, Arc<Slot<V>>>>,
    slot: Arc<Slot<V>>,
    key: Option<K>,
}

impl<K, V> Drop for Retire<'_, K, V>
where
    K: Eq + Hash,
{
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            // Publish a terminal state under the slot lock before touching
            // the map: a waiter either observes the terminal state or is
            // already parked (its `wait` released the lock atomically), so
            // no wakeup can land in the gap between election and arming.
            // A value the loader published (Ready) is never overwritten.
            // Lock order is slot-then-map, matching the waiter's
            // slot-held map probe, so no inversion is introduced.
            {
                let mut state = lock(&self.slot.state);
                if matches!(*state, SlotState::Pending) {
                    *state = SlotState::Failed;
                }
            }
            lock(self.inflight).remove(&key);
            self.slot.ready.notify_all();
        }
    }
}

/// A bounded, thread-safe get-or-load LRU cache.
///
/// Wraps a `Mutex<LruCache<K, V>>` plus a `load` closure invoked on a cache
/// miss. `get_or_load` keeps the hot path to a single lock acquisition on a
/// hit; on a miss it drops the lock, runs `load`, and re-acquires only to
/// insert the freshly loaded value.
///
/// Concurrent misses for one key coalesce: the first thread loads while the
/// rest wait on a per-key slot and share its success (no lock is ever held
/// across `load`, so distinct keys load in parallel). Loader errors are not
/// shared — waiters re-check the cache and re-enter election instead —
/// because errors are never cached and sharing them would impose an
/// `E: Clone` bound the API does not have.
///
/// Write-through consumers (caches filled explicitly via `insert`, never via
/// load-on-miss) can use the plain `get`/`insert`/`remove`/`contains`
/// accessors; the `load` closure is only ever invoked by `get_or_load`.
pub struct LoadCache<K, V, E> {
    inner: Mutex<LruCache<K, V>>,
    inflight: Mutex<HashMap<K, Arc<Slot<V>>>>,
    load: LruLoadFn<K, V, E>,
}

impl<K, V, E> LoadCache<K, V, E>
where
    K: Clone + Eq + Hash,
    V: Clone,
{
    /// Create a bounded cache holding up to `capacity` entries.
    ///
    /// `load` produces a value for a missing key (and may fail with `E`).
    /// Returns `Err("<what> capacity must be non-zero, got 0")` when
    /// `capacity` is zero — a `String`, not a typed error, because capacity
    /// is a call-site constant and the message is only ever logged.
    pub fn try_new(
        capacity: usize,
        load: impl Fn(&K) -> Result<V, E> + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let cap = crate::capacity::nonzero_capacity(capacity, "cache")?;
        Ok(Self {
            inner: Mutex::new(LruCache::new(cap)),
            inflight: Mutex::new(HashMap::new()),
            load: Box::new(load),
        })
    }

    /// Look up `key` without invoking the load closure. Returns a clone of the
    /// cached value, if present.
    pub fn get<Q>(&self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        lock(&self.inner).get(key).cloned()
    }

    /// `true` when `key` is present in the cache (never loads on a miss).
    pub fn contains<Q>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.get(key).is_some()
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

    /// Look up `key`, loading and caching it on a miss via the `load` closure.
    ///
    /// Concurrent misses for one key run exactly one `load`: the election
    /// winner loads (re-checking the cache first, in case a staggered
    /// arrival populated it) while losers wait on the key's slot and share
    /// its success. Losers observe loader errors — or a vanished loader —
    /// as a fallback to their own individual load, the pre-change
    /// behavior. No lock is held across `load`, so distinct keys proceed
    /// in parallel and re-entrant `load` closures cannot self-deadlock on
    /// the cache mutex (they behave like concurrent misses).
    pub fn get_or_load(&self, key: K) -> Result<V, E> {
        if let Some(value) = self.get(&key) {
            return Ok(value);
        }
        // Election loop: waiters that observe a failed or vanished loader
        // re-check the cache and re-enter election, so at most one load
        // runs at a time per key. A loader that fails returns its own
        // error directly without spinning.
        loop {
            enum Arrival<V> {
                Loader(Arc<Slot<V>>),
                Waiter(Arc<Slot<V>>),
            }
            let arrival = {
                let mut inflight = lock(&self.inflight);
                match inflight.entry(key.clone()) {
                    Entry::Vacant(entry) => {
                        let slot = Arc::new(Slot::new());
                        entry.insert(Arc::clone(&slot));
                        Arrival::Loader(slot)
                    }
                    Entry::Occupied(entry) => Arrival::Waiter(Arc::clone(entry.get())),
                }
            };
            let slot = match arrival {
                Arrival::Waiter(slot) => {
                    if let Some(value) = self.wait_for_slot(&key, &slot) {
                        return Ok(value);
                    }
                    if let Some(value) = self.get(&key) {
                        return Ok(value);
                    }
                    continue;
                }
                Arrival::Loader(slot) => slot,
            };
            // Loader path. The retire guard removes the entry (and wakes
            // stragglers) on every exit, including a panicking `load`.
            let _retire = Retire {
                inflight: &self.inflight,
                slot: Arc::clone(&slot),
                key: Some(key.clone()),
            };
            // A staggered arrival may have populated the cache between the
            // outer miss and the election win: share it instead of reloading.
            if let Some(value) = self.get(&key) {
                slot.publish(SlotState::Ready(Arc::new(value.clone())));
                return Ok(value);
            }
            match (self.load)(&key) {
                Ok(value) => {
                    self.insert(key, value.clone());
                    let shared = Arc::new(value);
                    slot.publish(SlotState::Ready(Arc::clone(&shared)));
                    // Sole-owner fast path: no waiter cloned the outcome, so
                    // return it without a second clone.
                    return Ok(Arc::try_unwrap(shared).unwrap_or_else(|s| s.as_ref().clone()));
                }
                Err(e) => {
                    slot.publish(SlotState::Failed);
                    return Err(e);
                }
            }
        }
    }

    /// Waiter path: share the in-flight load's success (`Some`), or report
    /// a failed or vanished loader (`None`) so the caller re-checks the
    /// cache and re-enters election.
    fn wait_for_slot(&self, key: &K, slot: &Arc<Slot<V>>) -> Option<V> {
        let mut state = lock(&slot.state);
        loop {
            match &*state {
                SlotState::Ready(shared) => return Some(shared.as_ref().clone()),
                SlotState::Failed => return None,
                SlotState::Pending => {
                    let loader_gone = lock(&self.inflight)
                        .get(key)
                        .is_none_or(|s| !Arc::ptr_eq(s, slot));
                    if loader_gone {
                        return None;
                    }
                    state = slot
                        .ready
                        .wait(state)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
            }
        }
    }

    /// Number of entries currently held.
    pub fn len(&self) -> usize {
        lock(&self.inner).len()
    }

    /// Remove all entries. The single clear path — backends compose this
    /// instead of tracking keys in a side set (a side set leaks under
    /// LRU-pressure eviction, which bypasses explicit `remove`).
    pub fn clear(&self) {
        lock(&self.inner).clear();
    }

    /// `true` when the cache holds no entries.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The maximum number of entries before the least-recently-used entry is
    /// evicted.
    pub fn capacity(&self) -> usize {
        lock(&self.inner).cap().get()
    }
}

/// A bounded, thread-safe cache that stores `Arc<V>` values so `get` returns
/// an `Arc::clone` (atomic refcount bump) instead of a `V::clone` (e.g. a
/// `Vec<f32>` 768-dim clone). Wraps `LoadCache<K, Arc<V>, E>` and reuses its
/// LRU + eviction logic without a second implementation.
///
/// Additive: `LoadCache<K,V,E>` is unchanged; this is the hot-path
/// optimization for large `V` (embeddings, `ContentNode` snapshots).
pub struct ArcLoadCache<K, V, E>(LoadCache<K, std::sync::Arc<V>, E>);

impl<K, V, E> ArcLoadCache<K, V, E>
where
    K: Clone + Eq + Hash,
    V: Clone,
{
    /// Create a bounded `ArcLoadCache` holding up to `capacity` entries.
    pub fn try_new(
        capacity: usize,
        load: impl Fn(&K) -> Result<std::sync::Arc<V>, E> + Send + Sync + 'static,
    ) -> Result<Self, String> {
        Ok(Self(LoadCache::try_new(capacity, load)?))
    }

    /// Look up `key`, returning an `Arc::clone` on hit (no `V::clone`).
    pub fn get<Q>(&self, key: &Q) -> Option<std::sync::Arc<V>>
    where
        K: std::borrow::Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.0.get(key)
    }

    /// Insert `value` under `key` (wrapped in `Arc`).
    pub fn insert(&self, key: K, value: std::sync::Arc<V>) {
        self.0.insert(key, value);
    }

    /// Convenience: insert an owned `V` by wrapping it in `Arc`.
    pub fn insert_owned(&self, key: K, value: V) {
        self.0.insert(key, std::sync::Arc::new(value));
    }

    /// Remove `key`, returning the evicted `Arc<V>` if present.
    pub fn remove<Q>(&self, key: &Q) -> Option<std::sync::Arc<V>>
    where
        K: std::borrow::Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.0.remove(key)
    }

    /// Look up `key`, loading and caching it on a miss via the `load` closure.
    pub fn get_or_load(&self, key: K) -> Result<std::sync::Arc<V>, E> {
        self.0.get_or_load(key)
    }

    /// Number of entries currently held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Remove all entries.
    pub fn clear(&self) {
        self.0.clear();
    }

    /// `true` when the cache holds no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The maximum number of entries before eviction.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.0.capacity()
    }
}

// ─── Shared cache vocabulary ────────────────────────────────────────────────
// Pure, sync, `tokio`-free: framing, admission, TTL, and key identity shared
// by every cache in the workspace. `fluent-llm` response/decision/embedding
// caches key, admit, expire, and coalesce through these pieces (re-exported
// from `fluent_llm::cache` so existing paths keep working). Miss election
// itself is not here: async callers use `fluent-concurrency`
// `AsyncLoadCache` (`tokio`-coupled), sync callers use `LoadCache` above.

/// Length-prefix framing shared by composite cache keys: each part is
/// preceded by its length as little-endian `u64`, so `"ab"+"c"` and
/// `"a"+"bc"` frame differently. Single-part response keys do not use
/// this (their `model:sha256(request)` format is pinned by goldens).
#[must_use]
pub fn frame_parts(parts: &[&[u8]]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for part in parts {
        bytes.extend_from_slice(&(part.len() as u64).to_le_bytes());
        bytes.extend_from_slice(part);
    }
    bytes
}

/// Shared admission vocabulary for caches: whether a freshly computed value
/// may be written at all.
///
/// Backward-compatible default is [`CacheAdmission::AdmitAll`]. Degraded or
/// fail-closed answers must gate through [`CacheAdmission::AdmitNonDegraded`]
/// so a degraded miss does not poison later calls with a confidently-served
/// stale fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CacheAdmission {
    /// Admit every value (the response-cache `set` legacy default).
    #[default]
    AdmitAll,
    /// Admit only non-degraded values; degraded values are dropped instead
    /// of cached.
    AdmitNonDegraded,
    /// Never admit (caching disabled / must-miss control group).
    AdmitNone,
}

impl CacheAdmission {
    /// Whether a value with `is_degraded` may be admitted under this policy.
    #[must_use]
    pub fn admits(self, is_degraded: bool) -> bool {
        match self {
            CacheAdmission::AdmitAll => true,
            CacheAdmission::AdmitNonDegraded => !is_degraded,
            CacheAdmission::AdmitNone => false,
        }
    }

    /// Content-addressed exemption leg: immutable values keyed by content
    /// hash (embedding vectors) admit exactly when non-empty, under the
    /// `AdmitAll` leg. Empty vectors are no-op passthrough that occupy no
    /// LRU slots.
    #[must_use]
    pub fn admits_vector(self, vector: &[f32]) -> bool {
        self.admits(false) && !vector.is_empty()
    }
}

/// TTL policy shared by expiring caches: `None` disables expiry, `Some`
/// expires entries whose age (`now_secs() - stored_at_secs`) reaches the
/// bound (`>=` comparison). The embedding cache is exempt
/// (content-addressed immutable vectors never expire: [`TtlPolicy::never`]).
#[derive(Debug, Clone, Copy, Default)]
pub struct TtlPolicy {
    /// `None` disables expiry.
    pub ttl: Option<std::time::Duration>,
}

impl TtlPolicy {
    /// Wrap an optional TTL bound.
    #[must_use]
    pub fn new(ttl: Option<std::time::Duration>) -> Self {
        Self { ttl }
    }

    /// No expiry: for content-addressed immutable values that live until
    /// LRU-pressure eviction.
    #[must_use]
    pub fn never() -> Self {
        Self { ttl: None }
    }

    /// The TTL bound (`None` = never expires).
    #[must_use]
    pub fn ttl(self) -> Option<std::time::Duration> {
        self.ttl
    }

    /// Whether an entry stored at `stored_at_secs` is expired.
    #[must_use]
    pub fn is_expired(self, stored_at_secs: u64) -> bool {
        match self.ttl {
            None => false,
            Some(ttl) => crate::time::now_secs().saturating_sub(stored_at_secs) >= ttl.as_secs(),
        }
    }
}

/// Identity of a cacheable value: the single key it is stored under. One
/// trait so keying has one vocabulary across response, decision, and
/// embedding caches; hash functions stay per-key-type on purpose (response
/// keys hash one opaque request blob with `sha256`, decision keys hash a
/// framed composite tuple with `blake3`, embedding keys hash content).
pub trait CacheIdentity {
    /// The store key for this value.
    fn cache_key(&self) -> String;
}

/// `(model, request_json)` identity: `"{model}:{sha256(request_json)}"`.
/// The single-part response-key format, pinned by goldens.
///
/// Deprecated: the canonical definition moved to
/// `fluent_llm::cache::ModelRequestKey` (response keying is LLM-domain
/// vocabulary). Kept until external consumers migrate; do not extend.
#[deprecated(note = "moved to fluent_llm::cache::ModelRequestKey")]
#[derive(Debug, Clone, Copy)]
pub struct ModelRequestKey<'a> {
    /// Model scope: the same request under another model must miss.
    pub model: &'a str,
    /// Opaque request blob (needs no boundary markers: one part).
    pub request_json: &'a str,
}

#[allow(deprecated)]
impl CacheIdentity for ModelRequestKey<'_> {
    fn cache_key(&self) -> String {
        format!(
            "{}:{}",
            self.model,
            crate::hash::sha256_hex(self.request_json.as_bytes())
        )
    }
}

/// Content-hash identity for immutable embedding vectors: hex of
/// `content_hash_with_model(text, model)`, extended by an optional namespace
/// (LoRA adapter) joined with a `\x00` separator that can never collide with
/// a bare model name, so `None` keys stay byte-identical to unscoped ones.
///
/// Deprecated: the canonical definition moved to
/// `fluent_llm::cache::EmbeddingContentKey` (embedding keying is LLM-domain
/// vocabulary). Kept until external consumers migrate; do not extend.
#[deprecated(note = "moved to fluent_llm::cache::EmbeddingContentKey")]
#[derive(Debug, Clone, Copy)]
pub struct EmbeddingContentKey<'a> {
    /// Model name scoping the content hash.
    pub model: &'a str,
    /// The embedded text.
    pub text: &'a str,
    /// Adapter namespace (`None` = default, unscoped).
    pub namespace: Option<&'a str>,
}

#[allow(deprecated)]
impl CacheIdentity for EmbeddingContentKey<'_> {
    fn cache_key(&self) -> String {
        let model = match self.namespace {
            Some(namespace) => format!("{}\x00{namespace}", self.model),
            None => self.model.to_string(),
        };
        crate::hash::hex_encode(&crate::hash::content_hash_with_model(self.text, &model))
    }
}

// The LLM response policy/keying lives in `fluent_llm::cache`; what stays is
// the generic cache mechanism (`LoadCache`, `ArcLoadCache`, weighted-LRU)
// plus the shared vocabulary above (framing, admission, TTL, identity).

// ─── Weighted-LRU eviction engine ─────────────────────────────────────────
//
// The canonical "evict the largest × coldest until under budget" engine. The
// residency/admission loop (`InstancePool`) composes these three functions.
// `ColdSnapshotIndex::evict` (the router's TTL metadata sweep) is a *predicate*
// filter, not a byte-budget eviction, so it intentionally does not use this
// engine.

/// The maximum coldness used as an overflow guard, and the coldness assigned
/// to an entity that was never used (`last_used < 0`). ~35k years in seconds.
const COLD_CAP: i64 = 1 << 40;

/// Eviction priority score: `freed_bytes * coldness`, where coldness is
/// seconds since `last_used` (capped at `COLD_CAP`; an entity never used is
/// maximally cold). A "cost of keeping" heuristic: the unit whose resident
/// footprint times its idle time is largest is the most valuable to evict. It
/// makes big cold footprints (a model's weights) outrank small hot ones, so
/// memory pressure reclaims the largest chunks while a just-used entity scores
/// near zero and stays.
pub fn eviction_score(freed_bytes: u64, last_used: i64, now: i64) -> u64 {
    let coldness = if last_used < 0 {
        COLD_CAP
    } else {
        now.saturating_sub(last_used).clamp(1, COLD_CAP)
    };
    freed_bytes.saturating_mul(coldness as u64)
}

/// Order `candidates` best-eviction-first: score descending, then `last_used`
/// ascending (the older of two equal-scoring units evicts first, so the
/// newer one is kept).
///
/// Returns the same candidates reordered (an owned `Vec<C>` — the caller
/// supplies the candidates it gathered and gets back an ordering it can feed
/// to [`evict_until_fit`]).
pub fn eviction_order<C>(
    candidates: Vec<C>,
    now: i64,
    freed_of: impl Fn(&C) -> u64,
    last_used_of: impl Fn(&C) -> i64,
) -> Vec<C> {
    // Scores precomputed once per candidate (Schwartzian transform): the old
    // comparator recomputed both scores on every comparison (O(n log n)
    // `saturating_mul`s). Same key order, same stable sort — same output.
    let mut scored: Vec<(u64, i64, C)> = candidates
        .into_iter()
        .map(|c| {
            let score = eviction_score(freed_of(&c), last_used_of(&c), now);
            let last = last_used_of(&c);
            (score, last, c)
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, _, c)| c).collect()
}

/// Evict candidates (already in [`eviction_order`]) until `used <= budget` or
/// (async-runtime feature)
/// `batch` candidates have been evicted.
///
/// `evict(&candidate)` performs the actual eviction and returns the freed
/// bytes, or `None` when the eviction failed (not counted toward `batch`).
/// Returns the updated `used` total and the number of successful evictions.
#[cfg(feature = "async-runtime")]
pub async fn evict_until_fit<C, F, Fut>(
    mut used: u64,
    budget: u64,
    batch: usize,
    candidates: Vec<C>,
    evict: F,
) -> (u64, usize)
where
    F: Fn(&C) -> Fut,
    Fut: std::future::Future<Output = Option<u64>>,
{
    let mut evicted = 0usize;
    for candidate in candidates {
        if used <= budget || evicted >= batch {
            break;
        }
        if let Some(freed) = evict(&candidate).await {
            evicted += 1;
            used = used.saturating_sub(freed);
        }
    }
    (used, evicted)
}

pub struct Budget {
    pub total: u64,
    pub minimum_remaining: u64,
}
impl Budget {
    pub fn allocation_budget(&self) -> Option<u64> {
        if self.total == 0 && self.minimum_remaining == 0 {
            return None;
        }
        Some(self.total.saturating_sub(self.minimum_remaining))
    }
    pub fn is_over_budget(&self, used: u64) -> bool {
        if let Some(budget) = self.allocation_budget() {
            used > budget
        } else {
            false
        }
    }
}
