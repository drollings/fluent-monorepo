#![forbid(unsafe_code)]

//! Unified composable embedding provider stack.
//!
//! Owns the provider contract (`EmbeddingProvider`), transport batch shape
//! (`BatchEmbedding`), validation, and storage seams. Model-specific
//! constructors (Ollama/OpenAI/Remote/GGUF/factory/catalog) stay in
//! `fluent-llm` as implementations of this trait; `fluent-db` offers generic
//! SQLite blob storage without depending on this crate; this crate adapts
//! that storage into an `EmbeddingStore`.

use std::sync::{Arc, Mutex};

use common_core::cache::CacheIdentity;
use common_core::sync::lock;

#[derive(Debug, thiserror::Error)]
pub enum EmbeddingError {
    #[error("unknown provider: {0}")]
    UnknownProvider(String),
    #[error("unknown embedding model reference: {0}")]
    CatalogNotFound(String),
    #[error("invalid embedding reference: unsupported model {0}")]
    InvalidEmbeddingReference(String),
    #[error("embedding request failed: {0}")]
    RequestFailed(String),
    #[error("invalid API URL")]
    InvalidApiUrl,
    #[error("insecure API URL")]
    InsecureApiUrl,
    #[error("SSRF blocked URL")]
    SsrfBlockedUrl,
    #[error("no API key provided")]
    NoApiKey,
    #[error("parse error: {0}")]
    ParseError(String),
    #[error("embedding batch size {size} exceeds model limit {max}")]
    BatchTooLarge { size: usize, max: usize },
    #[error("invalid embedding batch output: {0}")]
    InvalidBatchOutput(String),
    #[error("embedding catalog entry is not usable here: {0}")]
    InvalidCatalogEntry(String),
    #[error("embedding backend '{backend}' for '{reference}' has no factory constructor")]
    BackendNotWired {
        reference: String,
        backend: &'static str,
    },
    #[error("unknown embedding device: {0}")]
    InvalidDevice(String),
}

#[derive(Debug, Clone)]
pub struct BatchEmbedding {
    pub flat: Vec<f32>,
    pub count: usize,
    pub dims: usize,
}

impl BatchEmbedding {
    /// Unchecked accessor: panics when `i` is out of bounds.
    /// Prefer [`try_vector`](Self::try_vector) for input-derived indices.
    pub fn vector(&self, i: usize) -> &[f32] {
        let start = i.checked_mul(self.dims).expect("embedding index overflow");
        self.flat
            .get(
                start
                    ..start
                        .checked_add(self.dims)
                        .expect("embedding end overflow"),
            )
            .expect("embedding index out of bounds")
    }

    /// Checked accessor: returns `None` when `i` is out of bounds instead of
    /// panicking. Prefer over `vector` for input-derived indices.
    pub fn try_vector(&self, i: usize) -> Option<&[f32]> {
        if i >= self.count {
            return None;
        }
        let start = i.checked_mul(self.dims)?;
        let end = start.checked_add(self.dims)?;
        self.flat.get(start..end)
    }
}

/// Sync-first provider contract: `embed`/`embed_batch` are the canonical
/// legs and must never name a runtime (`tokio`, `fluent-concurrency`,
/// crossbeam, rayon) in their signatures, spawn work, or block on async.
/// `Send + Sync` so any caller may share the provider. Async is an opt-in
/// edge: the default `embed_async`/`embed_batch_async` delegate to sync and
/// callers compose whichever runner they already have. Local providers are
/// truly synchronous; a remote provider's sync leg is a convenience bridge
/// over its async core and must document itself as such.
#[async_trait::async_trait]
pub trait EmbeddingProvider: Send + Sync {
    fn name(&self) -> &'static str;
    fn dimensions(&self) -> u32;
    /// Embed one text synchronously. Runtime-free: no spawning, no blocking.
    fn embed(&self, text: &str) -> Result<Vec<f32>, EmbeddingError>;

    /// Embed a batch synchronously. Runtime-free: no spawning, no blocking.
    fn embed_batch(&self, texts: &[&str]) -> Result<BatchEmbedding, EmbeddingError>;

    /// Async edge (default: delegates to [`EmbeddingProvider::embed`]).
    async fn embed_async(&self, text: &str) -> Result<Vec<f32>, EmbeddingError> {
        self.embed(text)
    }

    /// Async batch edge (default: delegates to [`EmbeddingProvider::embed_batch`]).
    async fn embed_batch_async(&self, texts: &[&str]) -> Result<BatchEmbedding, EmbeddingError> {
        self.embed_batch(texts)
    }

    /// Batch embedding with per-input truncation indexes. The default impl
    /// reports no truncation; providers that shorten over-limit inputs
    /// override this and return the sorted indexes they truncated.
    fn embed_batch_with_truncation(
        &self,
        texts: &[&str],
    ) -> Result<(BatchEmbedding, Vec<usize>), EmbeddingError> {
        Ok((self.embed_batch(texts)?, Vec::new()))
    }
}

/// Reject batches larger than the model's `maxBatchSize` before any runtime
/// use. Callers pack cross-file batches; providers enforce the per-model cap.
pub fn validate_embed_batch(
    batch_size: usize,
    max_batch_size: usize,
) -> Result<(), EmbeddingError> {
    if batch_size > max_batch_size {
        return Err(EmbeddingError::BatchTooLarge {
            size: batch_size,
            max: max_batch_size,
        });
    }
    Ok(())
}

/// Validate a provider-produced batch: vector count, flat length, dimension
/// agreement, finite values, and truncation-index range.
pub fn check_embed_batch_output(
    batch: &BatchEmbedding,
    expected_count: usize,
    expected_dims: usize,
    truncated: &[usize],
) -> Result<(), EmbeddingError> {
    let invalid = |message: String| EmbeddingError::InvalidBatchOutput(message);
    if batch.count != expected_count {
        return Err(invalid(format!(
            "wrong number of vectors: expected {expected_count}, got {}",
            batch.count
        )));
    }
    if batch.dims != expected_dims {
        return Err(invalid(format!(
            "wrong dimension: expected {expected_dims}, got {}",
            batch.dims
        )));
    }
    if batch.flat.len() != expected_count * expected_dims {
        return Err(invalid(format!(
            "flat length {} does not match {expected_count}x{expected_dims}",
            batch.flat.len()
        )));
    }
    if !batch.flat.iter().all(|value| value.is_finite()) {
        return Err(invalid("non-finite vector value".to_string()));
    }
    let mut seen = std::collections::HashSet::new();
    for index in truncated {
        if *index >= expected_count || !seen.insert(index) {
            return Err(invalid(format!("invalid truncated input index {index}")));
        }
    }
    Ok(())
}

/// Content-hash identity for immutable embedding vectors: hex of
/// `content_hash_with_model(text, model)`, extended by an optional namespace
/// (LoRA adapter) joined with a `\x00` separator that can never collide with
/// a bare model name, so `None` keys stay byte-identical to unscoped ones.
///
/// Single home for this vocabulary: `fluent-llm` composes it from here
/// (it already depends on `vector-search`), never a second copy.
#[derive(Debug, Clone, Copy)]
pub struct EmbeddingContentKey<'a> {
    /// Model name scoping the content hash.
    pub model: &'a str,
    /// The embedded text.
    pub text: &'a str,
    /// Adapter namespace (`None` = default, unscoped).
    pub namespace: Option<&'a str>,
}

impl common_core::cache::CacheIdentity for EmbeddingContentKey<'_> {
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

/// Composable embedding-vector storage: opaque key to vector bytes.
/// Implementations must be `Send + Sync`; keys are content hashes
/// (`EmbeddingContentKey`), values are immutable vectors.
///
/// Persistence contract: no TTL, ever (immutable values — the analogue of
/// `TtlPolicy::never`; memory pressure evicts via LRU, SQLite rows live
/// until the file goes). Reuse is key-equality only, never similarity.
pub trait EmbeddingStore: Send + Sync {
    fn get(&self, key: &str) -> Option<Arc<Vec<f32>>>;
    fn put(&self, key: String, vec: Arc<Vec<f32>>);
    /// Persist alongside the source text for debuggability. The text is
    /// metadata only — identity is the key, reuse never consults it.
    /// The default ignores the text (memory stores keep no rows).
    fn put_with_text(&self, key: String, text: &str, vec: Arc<Vec<f32>>) {
        let _ = text;
        self.put(key, vec);
    }
}

/// One lock-striped shard of the embedding cache.
type CacheShard = Arc<Mutex<lru::LruCache<String, Arc<Vec<f32>>>>>;

/// Sharded in-memory LRU store. Pure concurrency tuning: every key routes
/// to exactly one shard, lookup is exact key-equality.
pub struct MemoryEmbeddingStore {
    shards: [CacheShard; CACHE_SHARDS],
}

pub const DEFAULT_CACHE_LIMIT: usize = 1024;
pub const CACHE_SHARDS: usize = 16;

pub fn shard_of(key: &str) -> usize {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    (hasher.finish() % CACHE_SHARDS as u64) as usize
}

impl MemoryEmbeddingStore {
    pub fn new(limit: usize) -> Result<Self, String> {
        let total = common_core::capacity::nonzero_capacity(limit, "embedding cache")?;
        let per_shard = common_core::capacity::nonzero_capacity(
            total.get().div_ceil(CACHE_SHARDS).max(1),
            "embedding cache shard",
        )?;
        Ok(Self {
            shards: [(); CACHE_SHARDS]
                .map(|()| Arc::new(Mutex::new(lru::LruCache::new(per_shard)))),
        })
    }

    /// Total resident entries (test observability + bounds).
    pub fn len(&self) -> usize {
        self.shards.iter().map(|s| lock(s).len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Entries resident in one shard (test observability).
    pub fn shard_len(&self, shard: usize) -> usize {
        lock(&self.shards[shard % CACHE_SHARDS]).len()
    }

    /// Cloned allocation for one key (test observability for Arc sharing).
    pub fn get_arc(&self, key: &str) -> Option<Arc<Vec<f32>>> {
        lock(&self.shards[shard_of(key)]).get(key).cloned()
    }
}

impl EmbeddingStore for MemoryEmbeddingStore {
    fn get(&self, key: &str) -> Option<Arc<Vec<f32>>> {
        lock(&self.shards[shard_of(key)]).get(key).cloned()
    }

    fn put(&self, key: String, vec: Arc<Vec<f32>>) {
        if let Ok(mut map) = self.shards[shard_of(&key)].lock() {
            map.put(key, vec);
        }
    }
}

/// Generic caching decorator over any provider + any store.
/// Content-addressed immutable values: every non-empty vector admits,
/// empty vectors are no-op passthrough occupying no slots.
pub struct CachedEmbeddingProvider<P: EmbeddingProvider, S: EmbeddingStore = MemoryEmbeddingStore> {
    inner: P,
    store: S,
    adapter: Option<String>,
}

impl<P: EmbeddingProvider> CachedEmbeddingProvider<P, MemoryEmbeddingStore> {
    pub fn new(inner: P) -> Self {
        Self::new_with_limit(inner, DEFAULT_CACHE_LIMIT)
    }

    pub fn new_with_limit(inner: P, limit: usize) -> Self {
        let per_shard_total = limit.div_ceil(CACHE_SHARDS).max(1);
        let _ = per_shard_total;
        let store = MemoryEmbeddingStore::new(limit.max(1)).expect("cache limit nonzero");
        Self {
            inner,
            store,
            adapter: None,
        }
    }

    pub fn try_new_with_limit(inner: P, limit: usize) -> Result<Self, String> {
        Ok(Self {
            inner,
            store: MemoryEmbeddingStore::new(limit)?,
            adapter: None,
        })
    }

    /// Total resident entries (memory store).
    pub fn len(&self) -> usize {
        self.store.len()
    }

    pub fn is_empty(&self) -> bool {
        self.store.len() == 0
    }

    /// Entries in one shard (memory store test observability).
    pub fn shard_len(&self, shard: usize) -> usize {
        self.store.shard_len(shard)
    }

    /// Cloned allocation for one key (Arc-sharing tests).
    pub fn cached_arc(&self, key: &str) -> Option<Arc<Vec<f32>>> {
        self.store.get_arc(key)
    }
}

impl<P: EmbeddingProvider, S: EmbeddingStore> CachedEmbeddingProvider<P, S> {
    pub fn with_store(inner: P, store: S) -> Self {
        Self {
            inner,
            store,
            adapter: None,
        }
    }

    /// Test observability: the wrapped provider (call counts live there).
    pub fn inner(&self) -> &P {
        &self.inner
    }

    #[must_use]
    pub fn with_adapter(mut self, adapter: impl Into<String>) -> Self {
        self.adapter = Some(adapter.into());
        self
    }

    #[must_use]
    pub fn adapter(&self) -> Option<&str> {
        self.adapter.as_deref()
    }

    pub fn cache_key(&self, text: &str) -> String {
        EmbeddingContentKey {
            model: self.inner.name(),
            text,
            namespace: self.adapter.as_deref(),
        }
        .cache_key()
    }

    fn admit_vector(vector: &[f32]) -> bool {
        !vector.is_empty()
    }
}

#[async_trait::async_trait]
impl<P: EmbeddingProvider + Send + Sync + 'static, S: EmbeddingStore + Send + Sync + 'static>
    EmbeddingProvider for CachedEmbeddingProvider<P, S>
{
    fn name(&self) -> &'static str {
        self.inner.name()
    }

    fn dimensions(&self) -> u32 {
        self.inner.dimensions()
    }

    fn embed(&self, text: &str) -> Result<Vec<f32>, EmbeddingError> {
        if text.is_empty() {
            return Ok(Vec::new());
        }
        let key = self.cache_key(text);
        if let Some(cached) = self.store.get(&key) {
            return Ok(cached.as_slice().to_vec());
        }
        let result = self.inner.embed(text)?;
        if Self::admit_vector(&result) {
            self.store
                .put_with_text(key, text, Arc::new(result.clone()));
        }
        Ok(result)
    }

    fn embed_batch(&self, texts: &[&str]) -> Result<BatchEmbedding, EmbeddingError> {
        let dims = self.dimensions() as usize;
        let mut flat = Vec::with_capacity(texts.len().saturating_mul(dims));
        let mut results: Vec<Option<Arc<Vec<f32>>>> = vec![None; texts.len()];

        let mut group_of: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
        let mut groups: Vec<(&str, Vec<usize>)> = Vec::new();
        for (i, text) in texts.iter().enumerate() {
            if text.is_empty() {
                results[i] = Some(Arc::new(Vec::new()));
                continue;
            }
            if let Some(&g) = group_of.get(text) {
                groups[g].1.push(i);
            } else {
                group_of.insert(text, groups.len());
                groups.push((text, vec![i]));
            }
        }

        let mut uncached_texts: Vec<&str> = Vec::new();
        let mut uncached_groups: Vec<usize> = Vec::new();
        for (g, (text, positions)) in groups.iter().enumerate() {
            let key = self.cache_key(text);
            if let Some(cached) = self.store.get(&key) {
                for &pos in positions {
                    results[pos] = Some(Arc::clone(&cached));
                }
            } else {
                uncached_texts.push(text);
                uncached_groups.push(g);
            }
        }

        if !uncached_texts.is_empty() {
            // Synchronous bridge: providers without async override run inline.
            // Async-only providers should be driven via `embed_batch_async`.
            let batch = self.inner.embed_batch(&uncached_texts)?;
            for (j, &g) in uncached_groups.iter().enumerate() {
                let vec = batch.try_vector(j).ok_or_else(|| {
                    EmbeddingError::ParseError(format!(
                        "batch returned fewer vectors than requested (requested {j})"
                    ))
                })?;
                let vec = Arc::new(vec.to_vec());
                if Self::admit_vector(&vec) {
                    let text = groups[g].0;
                    let key = self.cache_key(text);
                    self.store.put_with_text(key, text, Arc::clone(&vec));
                }
                for &pos in &groups[g].1 {
                    results[pos] = Some(Arc::clone(&vec));
                }
            }
        }

        for v in results.iter().flatten() {
            flat.extend_from_slice(v);
        }
        // Provider-declared dims once any vector exists (never inferred from
        // the populated width, so mixed empty/non-empty batches match the
        // async path). An all-empty batch keeps dims 0: with no vectors at
        // all it is the only shape-valid answer, and per-input `vector(i)`
        // callers map it to empty vectors instead of panicking.
        let out_dims = if flat.is_empty() { 0 } else { dims };
        Ok(BatchEmbedding {
            flat,
            count: texts.len(),
            dims: out_dims,
        })
    }

    async fn embed_async(&self, text: &str) -> Result<Vec<f32>, EmbeddingError> {
        if text.is_empty() {
            return Ok(Vec::new());
        }
        let key = self.cache_key(text);
        if let Some(cached) = self.store.get(&key) {
            return Ok(cached.as_slice().to_vec());
        }
        let result = self.inner.embed_async(text).await?;
        if Self::admit_vector(&result) {
            self.store
                .put_with_text(key, text, Arc::new(result.clone()));
        }
        Ok(result)
    }

    async fn embed_batch_async(&self, texts: &[&str]) -> Result<BatchEmbedding, EmbeddingError> {
        let mut results: Vec<Option<Arc<Vec<f32>>>> = vec![None; texts.len()];

        let mut group_of: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
        let mut groups: Vec<(&str, Vec<usize>)> = Vec::new();
        for (i, text) in texts.iter().enumerate() {
            if text.is_empty() {
                results[i] = Some(Arc::new(Vec::new()));
                continue;
            }
            if let Some(&g) = group_of.get(text) {
                groups[g].1.push(i);
            } else {
                group_of.insert(text, groups.len());
                groups.push((text, vec![i]));
            }
        }

        let mut uncached_texts: Vec<&str> = Vec::new();
        let mut uncached_groups: Vec<usize> = Vec::new();
        for (g, (text, positions)) in groups.iter().enumerate() {
            let key = self.cache_key(text);
            if let Some(cached) = self.store.get(&key) {
                for &pos in positions {
                    results[pos] = Some(Arc::clone(&cached));
                }
            } else {
                uncached_texts.push(text);
                uncached_groups.push(g);
            }
        }

        if !uncached_texts.is_empty() {
            let batch = self.inner.embed_batch_async(&uncached_texts).await?;
            for (j, &g) in uncached_groups.iter().enumerate() {
                let vec = batch.try_vector(j).ok_or_else(|| {
                    EmbeddingError::ParseError(format!(
                        "batch returned fewer vectors than requested (requested {j})"
                    ))
                })?;
                let vec = Arc::new(vec.to_vec());
                if Self::admit_vector(&vec) {
                    let text = groups[g].0;
                    let key = self.cache_key(text);
                    self.store.put_with_text(key, text, Arc::clone(&vec));
                }
                for &pos in &groups[g].1 {
                    results[pos] = Some(Arc::clone(&vec));
                }
            }
        }

        let dims = self.dimensions() as usize;
        let mut flat = Vec::with_capacity(texts.len().saturating_mul(dims));
        for v in results.iter().flatten() {
            flat.extend_from_slice(v);
        }
        // Preserve the pre-existing single-source-of-truth for dims on the
        // async path: provider-declared dims, not inferred width.
        let out_dims = dims;
        Ok(BatchEmbedding {
            flat,
            count: texts.len(),
            dims: out_dims,
        })
    }
}

pub struct NoopEmbedding {
    dims: u32,
}

impl NoopEmbedding {
    pub fn new(dims: u32) -> Self {
        Self { dims }
    }
}

impl EmbeddingProvider for NoopEmbedding {
    fn name(&self) -> &'static str {
        "none"
    }

    fn dimensions(&self) -> u32 {
        self.dims
    }

    fn embed(&self, _text: &str) -> Result<Vec<f32>, EmbeddingError> {
        Ok(Vec::new())
    }

    fn embed_batch(&self, texts: &[&str]) -> Result<BatchEmbedding, EmbeddingError> {
        Ok(BatchEmbedding {
            flat: vec![],
            count: texts.len(),
            dims: 0,
        })
    }
}

/// SQLite-backed store: thin adapter over `fluent-db` generic blob storage.
/// Lives here (not in `fluent-db`) so `fluent-db` stays ignorant of
/// embedding types — it only sees opaque `(key, blob)` pairs.
#[cfg(feature = "sqlite")]
pub struct SqliteEmbeddingStore {
    path: std::path::PathBuf,
}

#[cfg(feature = "sqlite")]
impl SqliteEmbeddingStore {
    pub fn new(path: std::path::PathBuf) -> Self {
        Self { path }
    }
}

#[cfg(feature = "sqlite")]
impl EmbeddingStore for SqliteEmbeddingStore {
    fn get(&self, key: &str) -> Option<Arc<Vec<f32>>> {
        let store = fluent_db::store::SqliteStore::open(&self.path).ok()?;
        let blob: Vec<u8> = store
            .with_conn(|conn| {
                let _ = fluent_db::embedding_cache::init_embedding_cache(conn);
                Ok(fluent_db::embedding_cache::read_embedding(conn, key).unwrap_or_default())
            })
            .ok()?;
        if blob.is_empty() || blob.len() % 4 != 0 {
            return None;
        }
        Some(Arc::new(
            blob.chunks_exact(4)
                .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect(),
        ))
    }

    fn put(&self, key: String, vec: Arc<Vec<f32>>) {
        self.put_with_text(key, "", vec);
    }

    /// Empty vectors never occupy rows: no row is written, so a later `get`
    /// misses and recomputes instead of serving a stored nothing.
    fn put_with_text(&self, key: String, text: &str, vec: Arc<Vec<f32>>) {
        if vec.is_empty() {
            return;
        }
        let Ok(store) = fluent_db::store::SqliteStore::open(&self.path) else {
            return;
        };
        let mut bytes = Vec::with_capacity(vec.len() * 4);
        for v in vec.iter() {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        let _ = store.with_conn(|conn| {
            let _ = fluent_db::embedding_cache::init_embedding_cache(conn);
            let _ = fluent_db::embedding_cache::write_embedding(conn, &key, text, &bytes);
            Ok::<_, fluent_db::error::DbError>(())
        });
    }
}

#[cfg(test)]
#[path = "../tests/contract_home.rs"]
mod contract_home_tests;

#[cfg(test)]
#[path = "../tests/embed_store.rs"]
mod embed_store_tests;
