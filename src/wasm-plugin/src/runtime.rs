//! WASM execution seams and the Extism backend.
//!
//! Moved verbatim from Coral (`src/coral/src/wasm_runtime.rs`): the trait
//! pair every caller programs against plus the production Extism backend.
//! Entry point stays `"execute"`; payload conventions are unchanged, so all
//! existing callers behave byte-identically.

use std::path::Path;

use thiserror::Error;

#[derive(Error, Debug)]
pub enum WasmError {
    #[error("IO error: {0}")]
    Io(#[from] common_core::error::IoError),
    #[error("plugin load failed: {0}")]
    PluginLoad(String),
    #[error("plugin call failed: {0}")]
    PluginCall(String),
}

common_core::impl_from_io_error!(WasmError);

pub trait WasmPlugin: Send {
    fn call(&mut self, payload: &[u8]) -> Result<Vec<u8>, WasmError>;
}

pub trait WasmRuntime: Send + Sync {
    fn load_plugin(&self, wasm_bytes: &[u8]) -> Result<Box<dyn WasmPlugin>, WasmError>;
    fn load_plugin_from_file(&self, path: &Path) -> Result<Box<dyn WasmPlugin>, WasmError>;

    /// Read the raw bytes behind `path`. Split out so content-keyed caches
    /// can hash before constructing: the hash must exist before the key
    /// does. The default implementation reads the filesystem; runtimes
    /// that serve bytes another way (tests, in-memory registries) override
    /// it. Callers that only need a plugin should prefer
    /// `load_plugin_from_file`.
    fn load_plugin_bytes(&self, path: &Path) -> Result<Vec<u8>, WasmError> {
        Ok(std::fs::read(path)?)
    }
}

pub struct ExtismWasmRuntime;

impl ExtismWasmRuntime {
    pub fn new() -> Self {
        Self
    }
}

impl Default for ExtismWasmRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl WasmRuntime for ExtismWasmRuntime {
    fn load_plugin(&self, wasm_bytes: &[u8]) -> Result<Box<dyn WasmPlugin>, WasmError> {
        let plugin = extism::Plugin::new(wasm_bytes, [], true)
            .map_err(|e| WasmError::PluginLoad(e.to_string()))?;

        Ok(Box::new(ExtismPlugin { plugin }))
    }

    fn load_plugin_from_file(&self, path: &Path) -> Result<Box<dyn WasmPlugin>, WasmError> {
        let wasm_bytes = std::fs::read(path)?;
        self.load_plugin(&wasm_bytes)
    }
}

struct ExtismPlugin {
    plugin: extism::Plugin,
}

impl WasmPlugin for ExtismPlugin {
    fn call(&mut self, payload: &[u8]) -> Result<Vec<u8>, WasmError> {
        let result = self
            .plugin
            .call("execute", payload)
            .map_err(|e| WasmError::PluginCall(e.to_string()))?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) struct MockPlugin;

    impl WasmPlugin for MockPlugin {
        fn call(&mut self, payload: &[u8]) -> Result<Vec<u8>, WasmError> {
            Ok(payload.to_vec())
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

    #[test]
    fn mock_plugin_echoes_payload() {
        let mut plugin = MockPlugin;
        assert_eq!(plugin.call(b"ping").expect("echo"), b"ping");
    }
}
