//! LLM response cache — the single owner.
//!
//! `ResponseCache` owns the LLM *policy/keying* (`"{model}:{sha256(request_json)}"`
//! plus TTL-lazy reads). Storage is a `CacheBackend` trait with two bundled
//! backends: bounded in-memory LRU (`MemoryBackend`) and caller-provided
//! durable stores. TTL lives in `ResponseCache`, capacity lives in the
//! backend — one vocabulary, no closure injection.
//!
//! Admission policy: `set` admits every response (backward-compatible
//! default). New code that must not retain degraded/fallback answers should
//! gate through [`CacheAdmission`] (e.g. [`CacheAdmission::AdmitNonDegraded`]
//! with [`ResponseCache::set_with_admission`]). Async concurrent misses
//! coalesce through [`ResponseCache::get_or_load_async`]: one upstream fetch
//! per key via an internal singleflight (`AsyncLoadCache`); the sync
//! [`ResponseCache::get`] stays fetch-only because it cannot drive an async
//! loader to completion (no runtime handle in a `&self` sync context —
//! blocking on async would deadlock a single-threaded runtime and starve a
//! multi-threaded one — so awaiting inside `get` is infeasible). Eviction
//! policy: TTL expiry evicts-on-read — [`ResponseCache::get`] deletes the
//! stale row via `evict_key` before returning `None`, so expired entries
//! never linger for a second read.
//!
//! The owner goldens in `tests/cache.rs` are the lasting contract.
//!
//! Cache identity is task-value freshness/identity, not endorsement — a
//! cache hit is never a correctness vote. Never silently change key/TTL.
//!
//! Unified vocabulary (shared by all three caches): length-prefix framing
//! ([`frame_parts`]), admission ([`CacheAdmission`]), TTL ([`TtlPolicy`]),
//! key identity ([`CacheIdentity`]), and singleflight (one upstream fetch
//! per key via `AsyncLoadCache`). Canonical home is `common_core::cache`
//! (re-exported here for compatibility). `ResponseCache` and
//! `DecisionCache` key, admit, expire, and coalesce through these shared
//! pieces; `CachedEmbeddingProvider` (embedding cache, owned by
//! `vector-search::embed` — see `embeddings`) is the documented exemption —
//! content-addressed immutable vectors admit unconditionally and never
//! expire, so only the capacity/keying legs apply. Hash functions
//! stay per-cache on purpose: response keys are `model:sha256(request)`
//! (one opaque request blob, pinned by the goldens) while decision keys
//! are `blake3` over a framed composite identity tuple.

use std::future::Future;
use std::sync::{Arc, Mutex};

use common_core::sync::lock;
use common_core::time::now_secs;
use fluent_concurrency::cache::AsyncLoadCache;
use serde_json::Value;

/// A cache entry storing an LLM response with a timestamp for TTL checks.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CachedResponse {
    /// Unix epoch seconds when this entry was stored.
    pub stored_at_secs: u64,
    /// The serialized LLM response JSON.
    pub response_json: Value,
}

// Shared vocabulary (framing, admission, TTL, key identity) is canonically
// owned by `common_core::cache` — the sync-pure, `tokio`-free home — and
// re-exported here so every existing `fluent_llm::cache::` path keeps
// working unchanged.
pub use common_core::cache::{CacheAdmission, CacheIdentity, TtlPolicy, frame_parts};

/// `(model, request_json)` identity: `"{model}:{sha256(request_json)}"`.
/// The canonical single-part response-key format, pinned by goldens.
/// (Moved here from `common_core::cache`: response keying is LLM-domain
/// vocabulary. The old path keeps a deprecated alias until external
/// consumers migrate.)
#[derive(Debug, Clone, Copy)]
pub struct ModelRequestKey<'a> {
    /// Model scope: the same request under another model must miss.
    pub model: &'a str,
    /// Opaque request blob (needs no boundary markers: one part).
    pub request_json: &'a str,
}

impl CacheIdentity for ModelRequestKey<'_> {
    fn cache_key(&self) -> String {
        format!(
            "{}:{}",
            self.model,
            common_core::hash::sha256_hex(self.request_json.as_bytes())
        )
    }
}

/// Content-hash identity for immutable embedding vectors: hex of
/// `content_hash_with_model(text, model)`, extended by an optional namespace
/// (LoRA adapter) joined with a `\x00` separator that can never collide with
/// a bare model name, so `None` keys stay byte-identical to unscoped ones.
/// (Moved here from `common_core::cache`: embedding keying is LLM-domain
/// vocabulary. The old path keeps a deprecated alias until external
/// consumers migrate.)
#[derive(Debug, Clone, Copy)]
pub struct EmbeddingContentKey<'a> {
    /// Model name scoping the content hash.
    pub model: &'a str,
    /// The embedded text.
    pub text: &'a str,
    /// Adapter namespace (`None` = default, unscoped).
    pub namespace: Option<&'a str>,
}

impl CacheIdentity for EmbeddingContentKey<'_> {
    fn cache_key(&self) -> String {
        let model = match self.namespace {
            Some(namespace) => format!("{}\x00{namespace}", self.model),
            None => self.model.to_string(),
        };
        common_core::hash::hex_encode(&common_core::hash::content_hash_with_model(
            self.text, &model,
        ))
    }
}

/// Raw key/value store behind `ResponseCache`. TTL and key format stay in
/// `ResponseCache`; the backend only stores opaque entries under opaque
/// keys with a bounded entry count.
pub trait CacheBackend: Send + Sync {
    fn fetch(&self, key: &str) -> Option<CachedResponse>;
    fn persist(&self, key: &str, entry: &CachedResponse);
    fn evict_key(&self, key: &str);
    fn evict_all(&self);
}

/// Bounded in-memory LRU backend (no TTL here — TTL is enforced lazily
/// by `ResponseCache::get`). `evict_all` clears the underlying LRU
/// directly: no side key set, so LRU-pressure eviction cannot leak
/// tracking state.
///
/// A thin LRU facade: it stores opaque entries under opaque keys and owns
/// no election — concurrent-miss coalescing is delegated to the
/// `AsyncLoadCache` singleflight table in [`ResponseCache`], the same
/// engine behind [`DecisionCache`](crate::decision::DecisionCache).
pub struct MemoryBackend {
    inner: Mutex<lru::LruCache<String, CachedResponse>>,
}

impl MemoryBackend {
    #[must_use = "a constructed backend must be stored, or the cache is lost"]
    pub fn new(capacity: usize) -> Result<Self, String> {
        let cap = common_core::capacity::nonzero_capacity(capacity, "cache")?;
        Ok(Self {
            inner: Mutex::new(lru::LruCache::new(cap)),
        })
    }
}

impl CacheBackend for MemoryBackend {
    fn fetch(&self, key: &str) -> Option<CachedResponse> {
        lock(&self.inner).get(key).cloned()
    }

    fn persist(&self, key: &str, entry: &CachedResponse) {
        lock(&self.inner).put(key.to_string(), entry.clone());
    }

    fn evict_key(&self, key: &str) {
        lock(&self.inner).pop(key);
    }

    fn evict_all(&self) {
        lock(&self.inner).clear();
    }
}

/// A backend-agnostic response cache for LLM completions.
///
/// Entries are lazily evicted — `get` returns `None` if the entry
/// exists but is older than the configured TTL.
///
/// Cache key format: `"{model}:{sha256(request_json)}"`.
///
/// The `singleflight` table coalesces concurrent async misses on one key to
/// a single upstream `loader` fetch (one leader loads, waiters share). It
/// stores `(entry, is_degraded)` so its admit predicate and the backend
/// persist path apply the same [`CacheAdmission`]; degraded entries withheld
/// by [`CacheAdmission::AdmitNonDegraded`] are usable once by the leader but
/// retained nowhere. Sync `get` cannot use it: a sync `&self` method has no
/// runtime handle to drive the async loader, so `get` stays fetch-only and
/// `get_or_load_async` is the singleflight seam. The table sits behind a
/// swap-on-clear [`Mutex`] of [`Arc`]s so `invalidate_all` can drop every
/// share without holding a lock across an await (in-flight loads keep their
/// `Arc` and drain naturally).
pub struct ResponseCache {
    backend: Arc<dyn CacheBackend>,
    ttl: Option<std::time::Duration>,
    singleflight: Mutex<Arc<SingleflightTable>>,
    singleflight_capacity: usize,
}

/// Default singleflight bound for [`ResponseCache::over_backend`], whose
/// backend capacity is caller-owned and unknown. `in_memory` reuses its own
/// `capacity` for both tables instead.
const SINGLEFLIGHT_DEFAULT_CAPACITY: usize = 1024;

/// Miss-coalescing table behind [`ResponseCache`]: one upstream fetch per
/// key, retaining `(entry, is_degraded)` so admission applies uniformly.
type SingleflightTable = AsyncLoadCache<String, (CachedResponse, bool), String>;

/// Key constructor for `(model, request_json)`: `"{model}:{sha256(request)}"`.
/// Delegates to the shared [`ModelRequestKey`] identity so the format has
/// one owner; the format itself is pinned by the
/// `control_key_format_is_model_colon_sha256` golden.
#[must_use]
pub fn response_key(model: &str, request_json: &str) -> String {
    ModelRequestKey {
        model,
        request_json,
    }
    .cache_key()
}

impl ResponseCache {
    /// Bounded in-memory cache with TTL-lazy reads.
    #[must_use = "a constructed cache must be stored, or entries are lost"]
    pub fn in_memory(capacity: usize, ttl: Option<std::time::Duration>) -> Result<Self, String> {
        Ok(Self {
            backend: Arc::new(MemoryBackend::new(capacity)?),
            ttl,
            singleflight: Mutex::new(Arc::new(AsyncLoadCache::try_new(capacity)?)),
            singleflight_capacity: capacity,
        })
    }

    /// Cache over a caller-provided backend (durable SQLite, Redis, …).
    #[must_use = "a constructed cache must be stored, or entries are lost"]
    pub fn over_backend(backend: Arc<dyn CacheBackend>, ttl: Option<std::time::Duration>) -> Self {
        Self {
            backend,
            ttl,
            singleflight: Mutex::new(Arc::new(
                AsyncLoadCache::try_new(SINGLEFLIGHT_DEFAULT_CAPACITY)
                    .expect("default singleflight capacity is nonzero"),
            )),
            singleflight_capacity: SINGLEFLIGHT_DEFAULT_CAPACITY,
        }
    }

    // Single-part key: the `model:sha256(request)` format is pinned by the
    // `control_key_format_is_model_colon_sha256` golden, so this
    // deliberately does not length-frame via `frame_parts` (one opaque
    // blob needs no boundary markers); it is the vocabulary's keying leg
    // for single-blob requests, mirrored by framed composites in the
    // decision cache. Construction delegates to [`response_key`] (the
    // shared [`ModelRequestKey`] identity) so the format has one owner.
    fn cache_key(model: &str, request_json: &str) -> String {
        response_key(model, request_json)
    }

    /// Look up a cached response. Returns `None` on miss or TTL expiry.
    /// Expired entries are evicted-on-read (`evict_key`) before returning
    /// `None`, so a stale row never survives its first expired read.
    /// Fetch-only: concurrent misses each miss independently — use
    /// [`get_or_load_async`](Self::get_or_load_async) to coalesce them.
    #[must_use]
    pub fn get(&self, model: &str, request_json: &str) -> Option<CachedResponse> {
        let key = Self::cache_key(model, request_json);
        let entry = self.backend.fetch(&key)?;
        if TtlPolicy::new(self.ttl).is_expired(entry.stored_at_secs) {
            self.backend.evict_key(&key);
            return None;
        }
        Some(entry)
    }

    /// Whether a singleflight-shared entry is already TTL-expired.
    fn is_expired(&self, entry: &CachedResponse) -> bool {
        TtlPolicy::new(self.ttl).is_expired(entry.stored_at_secs)
    }

    /// Async miss-coalescing read: fast-path TTL-aware backend `get`, else
    /// one elected `loader` fetch per key shared by concurrent waiters.
    ///
    /// `loader` resolves to `(response_json, is_degraded)`; `admission`
    /// gates both the backend persist and the singleflight retain, so
    /// [`CacheAdmission::AdmitNonDegraded`] withholds degraded answers in
    /// both tables while still handing the fresh value to this caller once.
    /// Loader errors (`Err`) are never retained anywhere — each waiter falls
    /// back to its own `loader` future, matching `AsyncLoadCache`. Callers
    /// with richer error types `map_err` to `String` before passing.
    ///
    /// The `loader` future is lazy (an `async` block runs nothing until
    /// polled): only the elected leader's future is polled, waiters sharing
    /// the hit drop theirs unpolled. TTL-expired singleflight rows are
    /// evicted before the election so a stale share cannot survive past its
    /// backend TTL (a hit that crosses a one-second TTL boundary
    /// mid-election may still be served once — TTL granularity is seconds,
    /// the election window microseconds).
    ///
    /// ```rust,no_run
    /// use fluent_llm::cache::{CacheAdmission, ResponseCache};
    ///
    /// # async fn example(cache: &ResponseCache) -> Result<(), String> {
    /// let hit = cache
    ///     .get_or_load_async(
    ///         "m",
    ///         r#"{"q":1}"#,
    ///         CacheAdmission::AdmitNonDegraded,
    ///         async { Ok::<_, String>((serde_json::json!({"ok": true}), false)) },
    ///     )
    ///     .await?;
    /// assert_eq!(hit.response_json["ok"], true);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn get_or_load_async<Fut>(
        &self,
        model: &str,
        request_json: &str,
        admission: CacheAdmission,
        loader: Fut,
    ) -> Result<CachedResponse, String>
    where
        Fut: Future<Output = Result<(Value, bool), String>> + Send,
    {
        // Fast path: serve a fresh backend row without touching singleflight.
        if let Some(hit) = self.get(model, request_json) {
            return Ok(hit);
        }
        let key = Self::cache_key(model, request_json);
        // Clone the current table under a short lock; the election below
        // holds only the clone, never the swap mutex, across awaits.
        let table = lock(&self.singleflight).clone();
        // Pre-election TTL sweep: a singleflight row outliving its backend
        // TTL must not be shared — evict it (and the backend row, already
        // evicted-on-read above when present) before electing.
        if let Some((stale, _)) = table.get(&key)
            && self.is_expired(&stale)
        {
            table.remove(&key);
            self.backend.evict_key(&key);
        }
        let (entry, _) = table
            .get_or_compute_with(
                key.clone(),
                async {
                    // Re-check under election: a previous leader may have
                    // persisted between our fast path and our election win.
                    if let Some(hit) = self.get(model, request_json) {
                        return Ok((hit, false));
                    }
                    let (response_json, is_degraded) = loader.await?;
                    let entry = CachedResponse {
                        stored_at_secs: now_secs(),
                        response_json,
                    };
                    if admission.admits(is_degraded) {
                        self.backend.persist(&key, &entry);
                    }
                    Ok((entry, is_degraded))
                },
                |(_, is_degraded)| admission.admits(*is_degraded),
            )
            .await?;
        Ok(entry)
    }

    /// Store a response in the cache (best-effort; failure is non-fatal).
    /// Admits unconditionally (the [`CacheAdmission::AdmitAll`] legacy
    /// default); use [`set_with_admission`](Self::set_with_admission) to
    /// withhold degraded responses.
    pub fn set(&self, model: &str, request_json: &str, response_json: Value) {
        self.set_with_admission(
            model,
            request_json,
            response_json,
            CacheAdmission::AdmitAll,
            false,
        );
    }

    /// Store a response subject to [`CacheAdmission`]: `is_degraded` marks
    /// fail-closed/degraded answers that [`CacheAdmission::AdmitNonDegraded`]
    /// must withhold. Backward-compatible: `set` delegates with
    /// `AdmitAll`, so existing callers are unaffected.
    pub fn set_with_admission(
        &self,
        model: &str,
        request_json: &str,
        response_json: Value,
        admission: CacheAdmission,
        is_degraded: bool,
    ) {
        if !admission.admits(is_degraded) {
            return;
        }
        let key = Self::cache_key(model, request_json);
        let entry = CachedResponse {
            stored_at_secs: now_secs(),
            response_json,
        };
        self.backend.persist(&key, &entry);
    }

    /// Remove a cached entry by model and request JSON.
    /// Clears the backend row and any singleflight share so a later
    /// `get_or_load_async` cannot resurrect the row.
    pub fn invalidate_key(&self, model: &str, request_json: &str) {
        let key = Self::cache_key(model, request_json);
        self.backend.evict_key(&key);
        lock(&self.singleflight).remove(&key);
    }

    /// Remove a cached entry by raw cache key.
    /// Clears the backend row and any singleflight share (see
    /// [`invalidate_key`](Self::invalidate_key)).
    pub fn invalidate_key_raw(&self, cache_key: &str) {
        self.backend.evict_key(cache_key);
        lock(&self.singleflight).remove(&String::from(cache_key));
    }

    /// Remove all cached entries.
    /// Swaps in a fresh singleflight table (same bound) alongside the
    /// backend clear, so later `get_or_load_async` calls cannot share
    /// pre-clear rows; in-flight loads keep their table and drain.
    pub fn invalidate_all(&self) {
        self.backend.evict_all();
        let fresh = AsyncLoadCache::try_new(self.singleflight_capacity)
            .expect("singleflight capacity was valid at construction");
        *lock(&self.singleflight) = Arc::new(fresh);
    }
}
