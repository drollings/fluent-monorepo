//! A single WASM plugin as a control-plane work unit.
//!
//! `WasmWorkUnit` is the `fluent-wvr` face of one loaded plugin: it owns no
//! scheduling or graph policy (those live in the workspace and executor),
//! only the translation from `WorkContext` to plugin bytes and back.
//! Execution budgets are *declared* here (`fuel`, `deadline_ms` fields and
//! the `default_timeout` override the batch reads) and *enforced* by the
//! executor, never by the unit itself — a unit that enforced its own
//! timeout could not be composed under a supervisor.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use fluent_wvr::prelude::*;
use internment::ArcIntern;

use crate::runtime::WasmPlugin;

/// One loaded plugin behind the uniform `WvrComponent` handle.
///
/// The config map is serialized as the call payload (same convention as
/// Coral's `WasmComponent`): the plugin decides what the keys mean. `fuel`
/// is recorded on every envelope for future guest-reported accounting and
/// is currently unenforced; `deadline_ms` feeds `default_timeout`, which is
/// what the supervised executor actually enforces.
pub struct WasmWorkUnit {
    name: String,
    plugin: Mutex<Box<dyn WasmPlugin>>,
    config: Mutex<HashMap<String, String>>,
    fuel: u64,
    deadline_ms: u64,
    version: u32,
    depends: Vec<ArcIntern<str>>,
    provides: Vec<ArcIntern<str>>,
}

impl WasmWorkUnit {
    pub fn new(name: impl Into<String>, plugin: Box<dyn WasmPlugin>) -> Self {
        Self {
            name: name.into(),
            plugin: Mutex::new(plugin),
            config: Mutex::new(HashMap::new()),
            fuel: u64::MAX,
            deadline_ms: 30_000,
            version: 1,
            depends: Vec::new(),
            provides: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_config(mut self, config: HashMap<String, String>) -> Self {
        self.config = Mutex::new(config);
        self
    }

    #[must_use]
    pub fn with_depends(mut self, deps: &[ArcIntern<str>]) -> Self {
        self.depends = deps.to_vec();
        self
    }

    #[must_use]
    pub fn with_provides(mut self, prov: &[ArcIntern<str>]) -> Self {
        self.provides = prov.to_vec();
        self
    }

    /// Replace the running plugin without touching identity, wiring, or
    /// config. The generation bump that makes the swap visible lives with
    /// the workspace revision that called this.
    pub fn swap_plugin(&self, plugin: Box<dyn WasmPlugin>) {
        *self.plugin.lock().unwrap() = plugin;
    }

    /// Replace the config map through shared ownership. Workspace-built
    /// units live behind `Arc` (the workspace owns them), so the
    /// `WvrFieldAccess` (`&mut self`) path cannot reach them after
    /// registration — dispatchers use this to stage per-execution inputs
    /// (notably the query) before snapshotting.
    pub fn set_config_shared(&self, config: HashMap<String, String>) {
        *self.config.lock().unwrap() = config;
    }
}

impl WvrWorkUnit for WasmWorkUnit {
    fn name(&self) -> &str {
        &self.name
    }
    fn depends(&self) -> &[ArcIntern<str>] {
        &self.depends
    }
    fn provides(&self) -> &[ArcIntern<str>] {
        &self.provides
    }
    fn execute(&self, _ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        let payload = serde_json::to_vec(&*self.config.lock().unwrap())
            .map_err(|e| WorkError::execution_display(format!("serialization: {e}")))?;
        let result = self
            .plugin
            .lock()
            .unwrap()
            .call(&payload)
            .map_err(|e| WorkError::execution_display(e.to_string()))?;
        // Best-effort JSON: structured plugin output stays structured, raw
        // bytes degrade to a string instead of failing the unit.
        let data: serde_json::Value = serde_json::from_slice(&result).unwrap_or_else(|_| {
            serde_json::Value::String(String::from_utf8_lossy(&result).into_owned())
        });
        Ok(WorkOutput::ok_with_data(
            format!("{} executed", self.name),
            data,
        ))
    }

    /// Host-enforced budget hook: the supervised executor reads this to
    /// size the per-node timeout. The unit itself never watches the clock.
    fn default_timeout(&self) -> Duration {
        Duration::from_millis(self.deadline_ms.max(1))
    }
}

impl WvrFieldAccess for WasmWorkUnit {
    fn set_field(&mut self, name: &str, value: &str) -> Result<(), FieldError> {
        match name {
            "fuel" => {
                let parsed: u64 = value
                    .parse()
                    .map_err(|e| FieldError::parse(name, format!("{e}")))?;
                if parsed == 0 {
                    return Err(FieldError::Constraint {
                        field: name.into(),
                        reason: "fuel must be non-zero".into(),
                    });
                }
                self.fuel = parsed;
                Ok(())
            }
            "deadline_ms" => {
                let parsed: u64 = value
                    .parse()
                    .map_err(|e| FieldError::parse(name, format!("{e}")))?;
                if parsed == 0 {
                    return Err(FieldError::Constraint {
                        field: name.into(),
                        reason: "deadline_ms must be non-zero".into(),
                    });
                }
                self.deadline_ms = parsed;
                Ok(())
            }
            "version" => {
                let parsed: u32 = value
                    .parse()
                    .map_err(|e| FieldError::parse(name, format!("{e}")))?;
                self.version = parsed;
                Ok(())
            }
            _ => Err(FieldError::NotFound(format!(
                "WasmWorkUnit has no field '{name}'"
            ))),
        }
    }

    fn get_field(&self, name: &str) -> Result<String, FieldError> {
        match name {
            "fuel" => Ok(self.fuel.to_string()),
            "deadline_ms" => Ok(self.deadline_ms.to_string()),
            "version" => Ok(self.version.to_string()),
            _ => Err(FieldError::NotFound(format!(
                "WasmWorkUnit has no field '{name}'"
            ))),
        }
    }

    fn field_names(&self) -> &'static [&'static str] {
        &["fuel", "deadline_ms", "version"]
    }
}

impl WvrDescribable for WasmWorkUnit {
    fn describe(&self) -> serde_json::Value {
        let mut doc = describe_wvr_work_unit(self.name(), self.depends(), self.provides(), None);
        doc["fuel"] = serde_json::json!(self.fuel);
        doc["deadline_ms"] = serde_json::json!(self.deadline_ms);
        doc["version"] = serde_json::json!(self.version);
        doc
    }
}

impl_wvr_component!(WasmWorkUnit);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::WasmError;

    struct EchoPlugin;

    impl WasmPlugin for EchoPlugin {
        fn call(&mut self, payload: &[u8]) -> Result<Vec<u8>, WasmError> {
            Ok(payload.to_vec())
        }
    }

    struct FailingPlugin;

    impl WasmPlugin for FailingPlugin {
        fn call(&mut self, _payload: &[u8]) -> Result<Vec<u8>, WasmError> {
            Err(WasmError::PluginCall("boom".into()))
        }
    }

    fn unit() -> WasmWorkUnit {
        WasmWorkUnit::new("echo_test", Box::new(EchoPlugin))
    }

    #[test]
    fn field_round_trip() {
        let mut unit = unit();
        unit.set_field("fuel", "1000").expect("set fuel");
        unit.set_field("deadline_ms", "250").expect("set deadline");
        unit.set_field("version", "3").expect("set version");
        assert_eq!(unit.get_field("fuel").expect("get"), "1000");
        assert_eq!(unit.get_field("deadline_ms").expect("get"), "250");
        assert_eq!(unit.get_field("version").expect("get"), "3");
    }

    #[test]
    fn unknown_field_is_not_found() {
        let mut unit = unit();
        assert!(unit.set_field("nope", "1").is_err());
        assert!(unit.get_field("nope").is_err());
    }

    #[test]
    fn unparsable_field_value_is_rejected() {
        let mut unit = unit();
        assert!(unit.set_field("fuel", "lots").is_err());
        assert!(unit.set_field("deadline_ms", "soon").is_err());
        assert!(unit.set_field("version", "v2").is_err());
    }

    #[test]
    fn zero_budget_is_rejected() {
        let mut unit = unit();
        assert!(unit.set_field("fuel", "0").is_err());
        assert!(unit.set_field("deadline_ms", "0").is_err());
        // A failed write leaves the previous value in place.
        assert_eq!(unit.get_field("fuel").expect("get"), u64::MAX.to_string());
    }

    #[test]
    fn describe_pins_shape() {
        let desc = unit().describe();
        assert_eq!(desc["name"], "echo_test");
        assert!(desc.get("depends").is_some(), "depends present");
        assert!(desc.get("provides").is_some(), "provides present");
        assert!(desc["fuel"].is_number(), "fuel is a JSON number");
        assert!(desc["deadline_ms"].is_number(), "deadline_ms is a number");
        assert!(desc["version"].is_number(), "version is a number");
    }

    #[test]
    fn execute_echoes_config_as_data() {
        let unit = WasmWorkUnit::new("exec_test", Box::new(EchoPlugin)).with_config(
            [("msg".to_string(), "hello".to_string())]
                .into_iter()
                .collect(),
        );
        let output = unit.execute(&WorkContext::default()).expect("execute");
        assert!(output.success);
        assert_eq!(output.data["msg"], "hello");
    }

    #[test]
    fn execute_failure_surfaces_work_error() {
        let unit = WasmWorkUnit::new("fail_test", Box::new(FailingPlugin));
        assert!(unit.execute(&WorkContext::default()).is_err());
    }

    #[test]
    fn default_timeout_follows_deadline() {
        let mut unit = unit();
        assert_eq!(unit.default_timeout(), Duration::from_secs(30));
        unit.set_field("deadline_ms", "250").expect("set");
        assert_eq!(unit.default_timeout(), Duration::from_millis(250));
    }

    #[test]
    fn binary_output_degrades_to_string() {
        struct BinaryPlugin;
        impl WasmPlugin for BinaryPlugin {
            fn call(&mut self, _payload: &[u8]) -> Result<Vec<u8>, WasmError> {
                Ok(vec![0xff, 0xfe, 0x00])
            }
        }
        let unit = WasmWorkUnit::new("bin_test", Box::new(BinaryPlugin));
        let output = unit.execute(&WorkContext::default()).expect("execute");
        assert!(output.success, "non-JSON output degrades, never fails");
        assert!(output.data.is_string());
    }
}
