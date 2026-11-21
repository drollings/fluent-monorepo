//! Content-hash LRU pool of loaded WASM plugins.
//!
//! Moved from Coral (`src/coral/src/wasm_runtime.rs`) and re-keyed:
//! `LoadCache` owns eviction, this struct owns hash-then-load. The lookup
//! path is a hint only — bytes are read first and the SHA-256 hex is the
//! key — so same-path revisions load fresh instances and identical bytes
//! share one entry.

use std::path::Path;
use std::sync::{Arc, Mutex};

use common_core::cache::LoadCache;
use common_core::hash::sha256_hex;

use crate::runtime::{WasmError, WasmPlugin, WasmRuntime};

pub type CachedPlugin = Arc<Mutex<Box<dyn WasmPlugin>>>;

/// LRU cache of loaded WASM plugins, keyed by content hash.
///
/// The lookup path is a hint only: bytes are read first, hashed with
/// SHA-256, and the hash is the cache key. A same-path revision therefore
/// loads a fresh instance instead of serving stale code, and identical
/// bytes from different paths share one instance. Which workspace revision
/// triggered a load is recorded at the graph layer that owns revisions;
/// the pool logs `(hash, path)` on every miss.
///
/// Concurrent misses for one hash may both load; the last insert wins and
/// both instances are equivalent by content equality, so no caller can
/// observe a wrong plugin — only a transient duplicate load.
pub struct PluginPool {
    plugins: LoadCache<String, CachedPlugin, WasmError>,
    runtime: Arc<dyn WasmRuntime>,
}

impl PluginPool {
    pub fn new(runtime: Arc<dyn WasmRuntime>, max_capacity: usize) -> Self {
        let cap = max_capacity.max(1);
        // Unreachable through the public API: every load stages bytes
        // first, so the content hash exists before any key is queried and
        // all inserts go through `insert`. It exists because the cache
        // requires a loader; if it ever fires, the loud error names the
        // missing staging step instead of silently misbehaving.
        let cache = LoadCache::try_new(cap, |key: &String| {
            Err::<CachedPlugin, WasmError>(WasmError::PluginLoad(format!(
                "no staged bytes for content {key}"
            )))
        })
        .expect("PluginPool capacity is non-zero");
        Self {
            plugins: cache,
            runtime,
        }
    }

    /// Return the cached plugin for the current bytes behind `path`, or
    /// load + cache a new one keyed by content hash.
    ///
    /// The caller receives an `Arc<Mutex<Box<dyn WasmPlugin>>>` and should
    /// lock it only for the duration of the `call`. On eviction the `Arc`
    /// stays valid (the caller may still hold a reference).
    pub fn get_or_load(&self, path: &str) -> Result<CachedPlugin, WasmError> {
        let bytes = self.runtime.load_plugin_bytes(Path::new(path))?;
        let hash = sha256_hex(&bytes);
        if let Some(hit) = self.plugins.get(&hash) {
            return Ok(hit);
        }
        let plugin = self
            .runtime
            .load_plugin(&bytes)
            .map(|plugin| Arc::new(Mutex::new(plugin)))?;
        self.plugins.insert(hash.clone(), Arc::clone(&plugin));
        tracing::info!(hash = %hash, path = %path, "plugin loaded");
        Ok(plugin)
    }

    /// Number of plugins currently held in the cache.
    pub fn cache_size(&self) -> usize {
        self.plugins.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::WasmRuntime;
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::Mutex;

    /// Runtime serving per-path bytes from an in-memory table, so a test
    /// can revise a path's content between loads — the revision scenario a
    /// path-keyed pool cannot see.
    struct VersionedRuntime {
        files: Mutex<HashMap<String, Vec<u8>>>,
    }

    impl VersionedRuntime {
        fn with_files(files: &[(&str, &[u8])]) -> Self {
            Self {
                files: Mutex::new(
                    files
                        .iter()
                        .map(|(path, bytes)| (path.to_string(), bytes.to_vec()))
                        .collect(),
                ),
            }
        }

        fn set_bytes(&self, path: &str, bytes: &[u8]) {
            self.files
                .lock()
                .unwrap()
                .insert(path.to_string(), bytes.to_vec());
        }
    }

    impl WasmRuntime for VersionedRuntime {
        fn load_plugin(&self, wasm_bytes: &[u8]) -> Result<Box<dyn WasmPlugin>, WasmError> {
            Ok(Box::new(MarkerPlugin {
                marker: wasm_bytes.to_vec(),
            }))
        }
        fn load_plugin_from_file(&self, path: &Path) -> Result<Box<dyn WasmPlugin>, WasmError> {
            let bytes = self.load_plugin_bytes(path)?;
            self.load_plugin(&bytes)
        }
        fn load_plugin_bytes(&self, path: &Path) -> Result<Vec<u8>, WasmError> {
            let key = path.to_string_lossy().into_owned();
            Ok(self
                .files
                .lock()
                .unwrap()
                .get(&key)
                .cloned()
                .unwrap_or_default())
        }
    }

    struct MarkerPlugin {
        marker: Vec<u8>,
    }

    impl WasmPlugin for MarkerPlugin {
        fn call(&mut self, _payload: &[u8]) -> Result<Vec<u8>, WasmError> {
            Ok(self.marker.clone())
        }
    }

    fn call_all(plugin: &CachedPlugin, payload: &[u8]) -> Vec<u8> {
        plugin.lock().unwrap().call(payload).expect("call")
    }

    // Failure-mode probe: a same-path revision must NOT keep serving the
    // stale instance. Fails against a path-keyed pool; passes once the pool
    // keys by content hash.
    #[test]
    fn same_path_new_bytes_is_not_stale() {
        let runtime = Arc::new(VersionedRuntime::with_files(&[("/rev.wasm", b"v1")]));
        let pool = PluginPool::new(runtime.clone(), 4);
        let first = pool.get_or_load("/rev.wasm").expect("load v1");
        assert_eq!(call_all(&first, b""), b"v1");

        runtime.set_bytes("/rev.wasm", b"v2");
        let second = pool.get_or_load("/rev.wasm").expect("load v2");
        assert!(
            !Arc::ptr_eq(&first, &second),
            "a revised path must load a fresh instance, never the stale one"
        );
        assert_eq!(call_all(&second, b""), b"v2");
    }

    #[test]
    fn same_path_same_bytes_returns_same_instance() {
        let runtime = Arc::new(VersionedRuntime::with_files(&[("/tool.wasm", b"v1")]));
        let pool = PluginPool::new(runtime, 4);
        let p1 = pool.get_or_load("/tool.wasm").unwrap();
        let p2 = pool.get_or_load("/tool.wasm").unwrap();
        assert!(
            Arc::ptr_eq(&p1, &p2),
            "unchanged content keeps serving the cached instance"
        );
        assert_eq!(pool.cache_size(), 1);
    }

    #[test]
    fn identical_bytes_share_one_instance_across_paths() {
        // Content addressing deduplicates: two paths with identical bytes
        // are the same plugin, not two entries.
        let runtime = Arc::new(VersionedRuntime::with_files(&[
            ("/tool_a.wasm", b"same"),
            ("/tool_b.wasm", b"same"),
        ]));
        let pool = PluginPool::new(runtime, 4);
        let p1 = pool.get_or_load("/tool_a.wasm").unwrap();
        let p2 = pool.get_or_load("/tool_b.wasm").unwrap();
        assert!(
            Arc::ptr_eq(&p1, &p2),
            "identical content shares one cached instance"
        );
        assert_eq!(pool.cache_size(), 1);
    }

    #[test]
    fn distinct_bytes_are_distinct_entries() {
        let runtime = Arc::new(VersionedRuntime::with_files(&[
            ("/tool_a.wasm", b"aaa"),
            ("/tool_b.wasm", b"bbb"),
        ]));
        let pool = PluginPool::new(runtime, 4);
        let p1 = pool.get_or_load("/tool_a.wasm").unwrap();
        let p2 = pool.get_or_load("/tool_b.wasm").unwrap();
        assert!(
            !Arc::ptr_eq(&p1, &p2),
            "different content yields different plugin instances"
        );
        assert_eq!(pool.cache_size(), 2);
    }

    #[test]
    fn lru_eviction_applies_to_content_entries() {
        let runtime = Arc::new(VersionedRuntime::with_files(&[
            ("/a.wasm", b"aaa"),
            ("/b.wasm", b"bbb"),
            ("/c.wasm", b"ccc"),
        ]));
        let pool = PluginPool::new(runtime, 2);
        let p1 = pool.get_or_load("/a.wasm").unwrap();
        let _p2 = pool.get_or_load("/b.wasm").unwrap();
        assert_eq!(pool.cache_size(), 2);
        // Adding a third entry evicts the least-recently-used (/a.wasm).
        let _p3 = pool.get_or_load("/c.wasm").unwrap();
        assert_eq!(pool.cache_size(), 2);
        let p1_new = pool.get_or_load("/a.wasm").unwrap();
        assert!(
            !Arc::ptr_eq(&p1_new, &p1),
            "evicted content is reloaded as a new instance"
        );
    }
}
