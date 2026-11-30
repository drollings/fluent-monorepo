//! `CachedEmbeddingProvider` behavior: one-inner-call dedup,
//! batch caching with order preservation, empty passthrough, eviction
//! bounds, and single-shard `Arc` sharing.

use super::*;

/// A provider that records every inner call behind the cache decorator.
struct RecordingProvider {
    calls: std::sync::Mutex<Vec<String>>,
    batch_calls: std::sync::Mutex<usize>,
    dims: u32,
    name: &'static str,
}

impl RecordingProvider {
    fn new(dims: u32) -> Self {
        Self::named(dims, "recording")
    }

    /// Same recorder under a different model identity: the cache key
    /// is `(model, adapter, text)`, so names scope isolation.
    fn named(dims: u32, name: &'static str) -> Self {
        Self {
            calls: std::sync::Mutex::new(Vec::new()),
            batch_calls: std::sync::Mutex::new(0),
            dims,
            name,
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn batch_calls(&self) -> usize {
        *self.batch_calls.lock().unwrap()
    }
}

impl EmbeddingProvider for RecordingProvider {
    fn name(&self) -> &'static str {
        self.name
    }

    fn dimensions(&self) -> u32 {
        self.dims
    }

    fn embed(&self, text: &str) -> Result<Vec<f32>, EmbeddingError> {
        self.calls.lock().unwrap().push(text.to_string());
        Ok(vec![text.len() as f32; self.dims as usize])
    }

    fn embed_batch(&self, texts: &[&str]) -> Result<BatchEmbedding, EmbeddingError> {
        *self.batch_calls.lock().unwrap() += 1;
        let flat: Vec<f32> = texts
            .iter()
            .flat_map(|t| vec![t.len() as f32; self.dims as usize])
            .collect();
        Ok(BatchEmbedding {
            flat,
            count: texts.len(),
            dims: self.dims as usize,
        })
    }
}

#[test]
fn cached_provider_calls_inner_once_per_text() {
    let cached = CachedEmbeddingProvider::new_with_limit(RecordingProvider::new(4), 16);
    let first = cached.embed("hello").unwrap();
    let second = cached.embed("hello").unwrap();
    assert_eq!(first, second);
    assert_eq!(first, vec![5.0; 4]);
    assert_eq!(cached.inner().calls(), vec!["hello".to_string()]);
    // A different text is a different key.
    let _ = cached.embed("world").unwrap();
    assert_eq!(cached.inner().calls().len(), 2);
}

#[tokio::test]
async fn cached_provider_batch_caches_per_text() {
    let cached = CachedEmbeddingProvider::new_with_limit(RecordingProvider::new(3), 16);
    let batch = cached.embed_batch_async(&["a", "bb", "a"]).await.unwrap();
    assert_eq!(batch.count, 3);
    assert_eq!(batch.dims, 3);
    assert_eq!(cached.inner().batch_calls(), 1);
    // Second identical batch is fully cached — no new inner batch call.
    let again = cached.embed_batch_async(&["a", "bb"]).await.unwrap();
    assert_eq!(again.count, 2);
    assert_eq!(cached.inner().batch_calls(), 1);
    // Per-text vectors survive the round trip in request order.
    assert_eq!(again.try_vector(0).unwrap(), &[1.0, 1.0, 1.0]);
    assert_eq!(again.try_vector(1).unwrap(), &[2.0, 2.0, 2.0]);
}

#[test]
fn cached_provider_empty_results_are_never_cached() {
    // The no-op path is passthrough: empty vectors occupy no LRU slots.
    let cached = CachedEmbeddingProvider::new_with_limit(NoopEmbedding::new(8), 16);
    let _ = cached.embed("anything").unwrap();
    let _ = cached.embed("").unwrap();
    assert_eq!(cached.len(), 0);
}

#[test]
fn cached_provider_hits_share_one_allocation() {
    // Repeat hits resolve to the same `Arc` — pointer equality, not just
    // value equality — and the key routes to exactly one shard.
    let cached = CachedEmbeddingProvider::new_with_limit(RecordingProvider::new(4), 64);
    let first = cached.embed("shared").unwrap();
    let second = cached.embed("shared").unwrap();
    assert_eq!(first, second);
    assert_eq!(cached.inner().calls(), vec!["shared".to_string()]);
    // Reach into the store: the stored `Arc` is one allocation.
    let key = cached.cache_key("shared");
    let stored = cached.cached_arc(&key).expect("key resident in store");
    assert_eq!(stored.as_slice(), first.as_slice());
    // Two reads of the stored `Arc` are the same allocation.
    let reread = cached.cached_arc(&key).expect("key still resident");
    assert!(std::sync::Arc::ptr_eq(&stored, &reread));
}

/// The cache is namespaced by `(model, adapter)`: a hit in one namespace
/// never serves another, while key-equality reuse is preserved inside a
/// namespace. The default (no adapter) namespace keeps today's behavior.
#[test]
fn embeddings_cache_namespace_isolates_adapters() {
    let base = CachedEmbeddingProvider::new_with_limit(RecordingProvider::new(4), 16);
    let lora = CachedEmbeddingProvider::new_with_limit(RecordingProvider::new(4), 16)
        .with_adapter("lora1");
    // Same text, same model, different adapter: a second inner call.
    let base_vec = base.embed("hello").unwrap();
    let lora_vec = lora.embed("hello").unwrap();
    assert_eq!(base_vec, lora_vec, "same content, same vector");
    assert_eq!(base.inner().calls(), vec!["hello".to_string()]);
    assert_eq!(lora.inner().calls(), vec!["hello".to_string()]);
    // Repeat in each namespace: hits, no new inner calls (reuse preserved
    // inside the namespace).
    let _ = base.embed("hello").unwrap();
    let _ = lora.embed("hello").unwrap();
    assert_eq!(base.inner().calls().len(), 1);
    assert_eq!(lora.inner().calls().len(), 1);
    // A second adapter is a third namespace.
    let lora2 = CachedEmbeddingProvider::new_with_limit(RecordingProvider::new(4), 16)
        .with_adapter("lora2");
    let _ = lora2.embed("hello").unwrap();
    assert_eq!(lora2.inner().calls(), vec!["hello".to_string()]);
}

/// The adapter namespace changes the key: namespaced and default keys for
/// the same text differ, while two default providers agree (compat: unset
/// adapter behaves exactly as today).
#[test]
fn embeddings_cache_default_namespace_key_unchanged() {
    let a = CachedEmbeddingProvider::new_with_limit(RecordingProvider::new(4), 16);
    let b = CachedEmbeddingProvider::new_with_limit(RecordingProvider::new(4), 16);
    let namespaced = CachedEmbeddingProvider::new_with_limit(RecordingProvider::new(4), 16)
        .with_adapter("lora1");
    assert_eq!(a.cache_key("hello"), b.cache_key("hello"));
    assert_ne!(
        a.cache_key("hello"),
        namespaced.cache_key("hello"),
        "adapter namespaces the key"
    );
    // Same adapter, same text: same key (reuse inside the namespace).
    let namespaced2 = CachedEmbeddingProvider::new_with_limit(RecordingProvider::new(4), 16)
        .with_adapter("lora1");
    assert_eq!(
        namespaced.cache_key("hello"),
        namespaced2.cache_key("hello")
    );
}

#[test]
fn cached_provider_evicts_when_full() {
    // Total capacity is shards × per-shard cap: inserting far more distinct
    // keys than the bound guarantees eviction deterministically (no hash
    // luck involved — `inserted - bound` entries must have been evicted).
    let limit = 160;
    let inserted = 2000;
    let provider = CachedEmbeddingProvider::new_with_limit(RecordingProvider::new(4), limit);
    for i in 0..inserted {
        let text = format!("text_{i}");
        let _ = provider.embed(&text);
    }
    let len = provider.len();
    assert!(
        len <= limit,
        "sharded cache stays within its total bound: {len} <= {limit}"
    );
    assert!(
        len < inserted,
        "eviction happened: {len} resident of {inserted} inserted"
    );
}

/// M11.2 control (kill on any stale serve): the cache key is
/// `(model, adapter, text)`, so a model-fingerprint change that
/// renames the provider isolates — the new name misses and
/// recomputes instead of serving the old name's vectors.
#[test]
fn embeddings_cache_isolates_model_names() {
    let a = CachedEmbeddingProvider::new_with_limit(RecordingProvider::named(4, "model-a"), 16);
    let b = CachedEmbeddingProvider::new_with_limit(RecordingProvider::named(4, "model-b"), 16);
    let from_a = a.embed("hello").unwrap();
    // Same text, different model: a miss, never a's vector.
    let from_b = b.embed("hello").unwrap();
    assert_eq!(a.inner().calls(), vec!["hello".to_string()]);
    assert_eq!(b.inner().calls(), vec!["hello".to_string()]);
    assert_eq!(from_a, from_b, "same content encodes identically");
    // Reuse stays inside the namespace on both sides.
    let _ = a.embed("hello").unwrap();
    let _ = b.embed("hello").unwrap();
    assert_eq!(a.inner().calls().len(), 1);
    assert_eq!(b.inner().calls().len(), 1);
}

/// M11.2 invalidation contract: caches are per-instance, so a
/// re-embed generation (new provider, same model name) starts empty
/// — a same-name model swap after reconstruction can never be served
/// stale from the previous generation's cache. No TTL involved: the
/// values are immutable per key, the instance is the epoch.
#[test]
fn embeddings_cache_dies_with_its_instance() {
    let first = CachedEmbeddingProvider::new_with_limit(RecordingProvider::named(4, "model-a"), 16);
    let _ = first.embed("hello").unwrap();
    assert_eq!(first.inner().calls().len(), 1);
    drop(first);
    // Same model name, new generation: a miss, never a ghost hit.
    let second =
        CachedEmbeddingProvider::new_with_limit(RecordingProvider::named(4, "model-a"), 16);
    let _ = second.embed("hello").unwrap();
    assert_eq!(
        second.inner().calls(),
        vec!["hello".to_string()],
        "new instance shares no state with the dropped one"
    );
}

/// The provider contract composes with every runner without naming any:
/// bare thread (no runtime), the shared sync→async bridge, and an explicit
/// multi-thread tokio runtime all serve the identical vector.
#[test]
fn provider_composes_across_all_three_runner_kinds() {
    let cached = CachedEmbeddingProvider::new_with_limit(RecordingProvider::new(4), 16);
    let sync_vec = cached.embed("runner").unwrap();
    let bridged = block_on_provider(cached.embed_async("runner")).unwrap();
    assert_eq!(bridged, sync_vec);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("multi-thread runtime");
    let mt = rt.block_on(cached.embed_async("runner")).unwrap();
    assert_eq!(mt, sync_vec);
}
