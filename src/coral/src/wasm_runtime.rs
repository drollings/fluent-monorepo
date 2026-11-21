//! WASM runtime delegation for Coral.
//!
//! Execution lives in `fluent-wasm-plugin` (seams, Extism backend,
//! content-hash pool, workspace, executor); this module re-exports those
//! items so existing `crate::wasm_runtime::X` paths keep resolving.
//! Coral owns tier policy (which tool, in which order, under which
//! fallback) in `tier_units` + `cache/reactor`, never execution
//! mechanics. The former `WasmComponent` is retired: `WasmWorkUnit` in
//! `fluent-wasm-plugin` is the control-plane wrapper, and selection +
//! single-node dispatch run through `SelectToolUnit`.
pub use fluent_wasm_plugin::pool::{CachedPlugin, PluginPool};
pub use fluent_wasm_plugin::runtime::{ExtismWasmRuntime, WasmError, WasmPlugin, WasmRuntime};

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::Arc;

    struct MockPlugin;

    impl WasmPlugin for MockPlugin {
        fn call(&mut self, payload: &[u8]) -> Result<Vec<u8>, WasmError> {
            Ok(payload.to_vec())
        }
    }

    struct MockRuntime;

    impl WasmRuntime for MockRuntime {
        fn load_plugin(&self, _wasm_bytes: &[u8]) -> Result<Box<dyn WasmPlugin>, WasmError> {
            Ok(Box::new(MockPlugin))
        }
        fn load_plugin_from_file(&self, _path: &Path) -> Result<Box<dyn WasmPlugin>, WasmError> {
            Ok(Box::new(MockPlugin))
        }
        // Deterministic per-path bytes: distinct paths hash distinctly so
        // content-keyed pool tests keep their path-identity expectations,
        // without touching the filesystem.
        fn load_plugin_bytes(&self, path: &Path) -> Result<Vec<u8>, WasmError> {
            Ok(path.as_os_str().as_encoded_bytes().to_vec())
        }
    }

    #[test]
    fn test_runtime_creation() {
        let runtime = ExtismWasmRuntime::new();
        let result = runtime.load_plugin(&[]);
        assert!(result.is_err());
    }

    #[test]
    fn test_load_plugin_file_not_found() {
        let runtime = ExtismWasmRuntime::new();
        let result = runtime.load_plugin_from_file(Path::new("/nonexistent/plugin.wasm"));
        assert!(result.is_err());
    }

    // --- PluginPool tests (delegation smoke: the pool itself lives in
    // `fluent-wasm-plugin` and is pinned there) ---

    #[test]
    fn test_plugin_pool_returns_same_instance_for_same_path() {
        let runtime: Arc<dyn WasmRuntime> = Arc::new(MockRuntime);
        let pool = PluginPool::new(runtime, 4);
        let p1 = pool.get_or_load("/fake/tool.wasm").unwrap();
        let p2 = pool.get_or_load("/fake/tool.wasm").unwrap();
        assert!(
            Arc::ptr_eq(&p1, &p2),
            "pool should return same Arc instance"
        );
        assert_eq!(pool.cache_size(), 1);
    }

    #[test]
    fn test_plugin_pool_different_paths_return_different_instances() {
        let runtime: Arc<dyn WasmRuntime> = Arc::new(MockRuntime);
        let pool = PluginPool::new(runtime, 4);
        let p1 = pool.get_or_load("/tool_a.wasm").unwrap();
        let p2 = pool.get_or_load("/tool_b.wasm").unwrap();
        assert!(
            !Arc::ptr_eq(&p1, &p2),
            "different paths should yield different plugin instances"
        );
        assert_eq!(pool.cache_size(), 2);
    }

    #[test]
    fn test_plugin_pool_lru_eviction() {
        let runtime: Arc<dyn WasmRuntime> = Arc::new(MockRuntime);
        let pool = PluginPool::new(runtime, 2);
        let p1 = pool.get_or_load("/a.wasm").unwrap();
        let _p2 = pool.get_or_load("/b.wasm").unwrap();
        assert_eq!(pool.cache_size(), 2);
        // Adding a third entry evicts the least-recently-used (/a.wasm)
        let _p3 = pool.get_or_load("/c.wasm").unwrap();
        assert_eq!(pool.cache_size(), 2);
        // /a.wasm was evicted — get_or_load loads a fresh instance
        let p1_new = pool.get_or_load("/a.wasm").unwrap();
        let p1_old = p1;
        assert!(
            !Arc::ptr_eq(&p1_new, &p1_old),
            "evicted plugin should be reloaded as a new instance"
        );
    }
}
