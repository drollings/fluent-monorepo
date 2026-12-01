//! Storage-seam pins: `EmbeddingStore` round-trips, bounds, and the
//! `CachedEmbeddingProvider::with_store` stacking (`produce → Store`).
//!
//! Memory is the row store; SQLite (over generic `fluent-db` row ops) is the
//! column store. Both speak opaque `(key, bytes)` — no embedding types cross
//! into `fluent-db`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[cfg(feature = "sqlite")]
use super::SqliteEmbeddingStore;
use super::{
    BatchEmbedding, CACHE_SHARDS, CachedEmbeddingProvider, EmbeddingError, EmbeddingProvider,
    EmbeddingStore, MemoryEmbeddingStore,
};

struct Fixed {
    dims: u32,
    calls: Mutex<Vec<String>>,
    batch_calls: Mutex<usize>,
}

impl Fixed {
    fn new(dims: u32) -> Self {
        Self {
            dims,
            calls: Mutex::new(Vec::new()),
            batch_calls: Mutex::new(0),
        }
    }
}

impl EmbeddingProvider for Fixed {
    fn name(&self) -> &'static str {
        "test-fixed-store"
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
fn memory_store_round_trip_and_bounds() {
    let store = MemoryEmbeddingStore::new(16).expect("limit nonzero");
    assert!(store.is_empty());
    store.put("k1".to_string(), Arc::new(vec![1.0, 2.0]));
    store.put("k2".to_string(), Arc::new(vec![3.0]));
    assert_eq!(store.get("k1").unwrap().as_slice(), &[1.0, 2.0]);
    assert_eq!(store.get("k2").unwrap().as_slice(), &[3.0]);
    assert!(store.get("missing").is_none());
    assert_eq!(store.len(), 2);
    // Overwrite replaces.
    store.put("k1".to_string(), Arc::new(vec![9.0]));
    assert_eq!(store.get("k1").unwrap().as_slice(), &[9.0]);
    assert_eq!(store.len(), 2);
}

#[test]
fn memory_store_stays_within_total_bound() {
    // Limit is a multiple of the shard count so the per-shard ceiling sums
    // exactly to the bound.
    let limit = CACHE_SHARDS * 10;
    let store = MemoryEmbeddingStore::new(limit).expect("limit nonzero");
    for i in 0..(limit * 4) {
        store.put(format!("key_{i}"), Arc::new(vec![i as f32]));
    }
    assert!(
        store.len() <= limit,
        "sharded LRU must respect the total bound: {} <= {limit}",
        store.len()
    );
}

#[cfg(feature = "sqlite")]
#[test]
fn sqlite_store_round_trip_miss_overwrite_and_corrupt() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("embeddings.sqlite");
    let store = SqliteEmbeddingStore::new(path.clone());

    // Miss on a fresh file (table self-creates): no error, no panic.
    assert!(store.get("absent").is_none());

    // Round trip.
    store.put("k1".to_string(), Arc::new(vec![1.0, 2.5]));
    assert_eq!(store.get("k1").unwrap().as_slice(), &[1.0, 2.5]);

    // Overwrite replaces.
    store.put("k1".to_string(), Arc::new(vec![7.0]));
    assert_eq!(store.get("k1").unwrap().as_slice(), &[7.0]);

    // Corrupt row (length % 4 != 0) reads as miss, never panics.
    let raw = fluent_db::store::SqliteStore::open(&path).expect("open sqlite store for corruption");
    raw.with_conn(|conn| {
        fluent_db::embedding_cache::init_embedding_cache(conn).expect("init table");
        fluent_db::embedding_cache::write_embedding(conn, "bad", "bad text", &[1, 2, 3])
            .expect("write corrupt row");
        Ok::<_, fluent_db::error::DbError>(())
    })
    .expect("corrupt write");
    assert!(store.get("bad").is_none());
}

struct MapStore {
    map: Mutex<HashMap<String, Arc<Vec<f32>>>>,
}

impl MapStore {
    fn new() -> Self {
        Self {
            map: Mutex::new(HashMap::new()),
        }
    }
}

impl EmbeddingStore for MapStore {
    fn get(&self, key: &str) -> Option<Arc<Vec<f32>>> {
        self.map.lock().unwrap().get(key).cloned()
    }

    fn put(&self, key: String, vec: Arc<Vec<f32>>) {
        self.map.lock().unwrap().insert(key, vec);
    }
}

#[test]
fn with_store_dedups_through_any_store() {
    let inner = Fixed::new(4);
    let cached = CachedEmbeddingProvider::with_store(inner, MapStore::new());
    let first = cached.embed("hello").expect("embed");
    let second = cached.embed("hello").expect("cached embed");
    assert_eq!(first, second);
    assert_eq!(cached.inner().calls.lock().unwrap().len(), 1);

    // Batch fan-out dedups repeated texts into one inner batch call.
    let batch = cached.embed_batch(&["a", "bb", "a"]).expect("batch");
    assert_eq!(batch.count, 3);
    assert_eq!(*cached.inner().batch_calls.lock().unwrap(), 1);
    assert_eq!(batch.try_vector(0).unwrap(), batch.try_vector(2).unwrap());
}

#[test]
fn sync_and_async_batch_agree_on_declared_dims() {
    // Mixed empty/non-empty batch: both paths report provider-declared dims,
    // never dims inferred from the populated width.
    let cached = CachedEmbeddingProvider::new_with_limit(Fixed::new(4), 16);
    let sync_out = cached.embed_batch(&["", "hello"]).expect("sync batch");
    let async_out = common_core::runtime::block_on(cached.embed_batch_async(&["", "hello"]))
        .expect("async batch");
    assert_eq!(sync_out.count, 2);
    assert_eq!(async_out.count, 2);
    assert_eq!(sync_out.dims, 4, "sync must use declared dims");
    assert_eq!(async_out.dims, 4, "async uses declared dims");
    assert_eq!(sync_out.flat.len(), 4);
    assert_eq!(async_out.flat.len(), 4);
}

/// An all-empty batch stays shape-valid (`dims == 0`, one empty vector per
/// input): per-input `vector(i)` callers map it to empty vectors instead of
/// panicking, on the sync path that serves them.
#[test]
fn all_empty_batch_reports_zero_dims() {
    let cached = CachedEmbeddingProvider::new_with_limit(Fixed::new(4), 16);
    let out = cached.embed_batch(&["", ""]).expect("batch");
    assert_eq!(out.count, 2);
    assert_eq!(out.dims, 0);
    assert!(out.flat.is_empty());
}

/// A failed embed never becomes a stored vector: `Err` is fail-open signal,
/// never inventory. The next call retries the inner provider.
#[test]
fn embed_errors_are_never_stored() {
    struct Failing;
    impl EmbeddingProvider for Failing {
        fn name(&self) -> &'static str {
            "test-failing"
        }
        fn dimensions(&self) -> u32 {
            4
        }
        fn embed(&self, _text: &str) -> Result<Vec<f32>, EmbeddingError> {
            Err(EmbeddingError::RequestFailed("boom".to_string()))
        }
        fn embed_batch(&self, _texts: &[&str]) -> Result<BatchEmbedding, EmbeddingError> {
            Err(EmbeddingError::RequestFailed("boom".to_string()))
        }
    }
    let cached = CachedEmbeddingProvider::new_with_limit(Failing, 16);
    assert!(cached.embed("hello").is_err());
    assert!(cached.embed_batch(&["a", "b"]).is_err());
    assert!(cached.is_empty(), "errors occupy no rows");
    assert!(cached.cached_arc(&cached.cache_key("hello")).is_none());
}

/// Adversarial duplicate-heavy stream: a hot key re-embedded hundreds of
/// times costs exactly one inner call and one resident row — dedup holds no
/// matter how skewed the stream is, so `len <= limit` cannot be forced.
#[test]
fn duplicate_heavy_stream_costs_one_inner_call() {
    let cached = CachedEmbeddingProvider::new_with_limit(Fixed::new(4), 160);
    for _ in 0..500 {
        cached.embed("hot key").expect("embed");
    }
    assert_eq!(cached.inner().calls.lock().unwrap().len(), 1);
    assert_eq!(cached.len(), 1);
    for _ in 0..200 {
        cached
            .embed_batch(&["hot key", "hot key", "cold"])
            .expect("batch");
    }
    // "hot key" was already resident; only "cold" cost one inner batch call.
    assert_eq!(*cached.inner().batch_calls.lock().unwrap(), 1);
    assert!(cached.len() <= 160, "bound holds under duplicates");
}

/// Persistent rows carry the source text beside the hash: `query_hash` is the
/// `EmbeddingContentKey` hex (identity), `query_text` is the debuggable
/// source (metadata only — reuse never consults it).
#[cfg(feature = "sqlite")]
#[test]
fn sqlite_row_carries_content_key_and_source_text() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("embeddings.sqlite");
    let cached =
        CachedEmbeddingProvider::with_store(Fixed::new(4), SqliteEmbeddingStore::new(path.clone()));
    let text = "persistence probe";
    cached.embed(text).expect("embed");
    let expected_key = cached.cache_key(text);
    // Same text under the same model must key identically (key-equality
    // reuse); different text must key differently (never similarity).
    assert_eq!(cached.cache_key(text), expected_key);
    assert_ne!(cached.cache_key(text), cached.cache_key("unrelated text"));

    let raw = fluent_db::store::SqliteStore::open(&path).expect("open store");
    let (hash, stored_text): (String, String) = raw
        .with_conn(|conn| {
            fluent_db::query::query_row(
                conn,
                "SELECT query_hash, query_text FROM embedding_cache",
                (),
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
        })
        .expect("read row")
        .expect("one row");
    assert_eq!(hash, expected_key, "row keyed by content-hash hex");
    assert_eq!(stored_text, text, "source text persisted beside the hash");
}

/// Empty vectors never occupy persistent rows: not stored, not served.
#[cfg(feature = "sqlite")]
#[test]
fn sqlite_store_never_persists_empty_vectors() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("embeddings.sqlite");
    let store = SqliteEmbeddingStore::new(path.clone());
    // The table may not exist yet (empty writes must not create rows, let
    // alone tables): ensure it explicitly so the row-absence check is exact.
    fluent_db::store::SqliteStore::open(&path)
        .expect("open store")
        .with_conn(|conn| {
            fluent_db::embedding_cache::init_embedding_cache(conn)
                .map_err(fluent_db::error::DbError::from)?;
            Ok::<_, fluent_db::error::DbError>(())
        })
        .expect("init table");
    store.put_with_text("empty".to_string(), "", Arc::new(Vec::new()));
    assert!(store.get("empty").is_none());
    let raw = fluent_db::store::SqliteStore::open(&path).expect("open store");
    let count: i64 = raw
        .with_conn(|conn| {
            fluent_db::query::query_row(
                conn,
                "SELECT COUNT(*) FROM embedding_cache WHERE query_hash = 'empty'",
                (),
                |row| row.get::<_, i64>(0),
            )
        })
        .expect("count rows")
        .unwrap_or(0);
    assert_eq!(count, 0, "no row written for an empty vector");
}

/// Shared-file isolation: same text under another model or adapter misses and
/// recomputes (per-key namespaces), then hits within its own namespace.
#[cfg(feature = "sqlite")]
#[test]
fn sqlite_store_isolates_model_and_adapter_namespaces() {
    #[derive(Clone)]
    struct Named {
        name: &'static str,
        log: Arc<Mutex<Vec<String>>>,
    }
    impl EmbeddingProvider for Named {
        fn name(&self) -> &'static str {
            self.name
        }
        fn dimensions(&self) -> u32 {
            4
        }
        fn embed(&self, text: &str) -> Result<Vec<f32>, EmbeddingError> {
            self.log.lock().unwrap().push(text.to_string());
            Ok(vec![text.len() as f32; 4])
        }
        fn embed_batch(&self, texts: &[&str]) -> Result<BatchEmbedding, EmbeddingError> {
            let flat: Vec<f32> = texts.iter().flat_map(|t| vec![t.len() as f32; 4]).collect();
            Ok(BatchEmbedding {
                flat,
                count: texts.len(),
                dims: 4,
            })
        }
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("embeddings.sqlite");
    let log_a: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log_b: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let a = CachedEmbeddingProvider::with_store(
        Named {
            name: "model-a",
            log: Arc::clone(&log_a),
        },
        SqliteEmbeddingStore::new(path.clone()),
    );
    let b = CachedEmbeddingProvider::with_store(
        Named {
            name: "model-b",
            log: Arc::clone(&log_b),
        },
        SqliteEmbeddingStore::new(path.clone()),
    );
    let a_lora = CachedEmbeddingProvider::with_store(
        Named {
            name: "model-a",
            log: Arc::new(Mutex::new(Vec::new())),
        },
        SqliteEmbeddingStore::new(path.clone()),
    )
    .with_adapter("lora1");
    // Same text, other model / adapter: miss + recompute, never served stale.
    a.embed("shared").expect("embed");
    b.embed("shared").expect("embed");
    a_lora.embed("shared").expect("embed");
    assert_eq!(log_a.lock().unwrap().len(), 1);
    assert_eq!(log_b.lock().unwrap().len(), 1);
    // Repeat in each namespace: hits, no new inner calls.
    a.embed("shared").expect("embed");
    b.embed("shared").expect("embed");
    a_lora.embed("shared").expect("embed");
    assert_eq!(log_a.lock().unwrap().len(), 1);
    assert_eq!(log_b.lock().unwrap().len(), 1);
}
