#![allow(unused_imports)]
#[allow(unused_imports)]
use fluent_wvr::dynamic::*;
use fluent_wvr::prelude::*;
use fluent_wvr::{FieldError, WvrComponent, WvrDescribable, WvrFieldAccess, WvrWorkUnit};
use std::collections::HashMap;
use std::sync::Arc;

use fluent_wvr::prelude::*;
use fluent_wvr::wvr_component_downcast_ref;

// The `Result` wrap is required: the executor signature must match `DynamicExecutor`.
#[allow(clippy::unnecessary_wraps)]
fn echo_executor(
    _ctx: &WorkContext,
    config: &HashMap<String, String>,
) -> Result<WorkOutput, WorkError> {
    let retries = config.get("retries").cloned().unwrap_or_default();
    Ok(WorkOutput::ok_with_data(
        format!("configured retries={retries}"),
        serde_json::json!({ "retries": retries }),
    ))
}

#[test]
fn assembles_and_executes_from_config_map() {
    let mut comp = DynamicComponent::new("db.tool", Arc::new(echo_executor) as DynamicExecutor)
        .with_field_keys(&["retries", "timeout_ms"]);

    comp.set_field("retries", "3").unwrap();
    assert_eq!(comp.get_field("retries").unwrap(), "3");
    assert_eq!(comp.field_names(), &["retries", "timeout_ms"]);

    let ctx = WorkContext::default();
    let out = comp.execute(&ctx).unwrap();
    assert!(out.success);
    assert_eq!(out.data["retries"], "3");
}

#[test]
fn unknown_field_errors_on_get() {
    let comp = DynamicComponent::new("db.tool", Arc::new(echo_executor) as DynamicExecutor);
    assert!(matches!(
        comp.get_field("missing"),
        Err(FieldError::NotFound(_))
    ));
}

#[test]
fn poisoned_config_recovers_without_panic() {
    fn panicking_executor(
        _ctx: &WorkContext,
        _config: &HashMap<String, String>,
    ) -> Result<WorkOutput, WorkError> {
        panic!("executor boom")
    }
    let comp = DynamicComponent::new("db.tool", Arc::new(panicking_executor) as DynamicExecutor);
    let ctx = WorkContext::default();
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| comp.execute(&ctx)));
    assert!(caught.is_err(), "executor panic must propagate");
    // The config lock is poisoned now; field access must recover, not panic.
    assert!(matches!(
        comp.get_field("anything"),
        Err(FieldError::NotFound(_))
    ));
}

#[test]
fn erases_to_uniform_handle() {
    let comp = DynamicComponent::new("db.tool", Arc::new(echo_executor) as DynamicExecutor);
    let handle: Arc<dyn WvrComponent> = Arc::new(comp);
    let ctx = WorkContext::default();
    assert!(handle.execute(&ctx).is_ok());
    assert!(handle.describe().get("type").is_some());
    assert!(wvr_component_downcast_ref::<DynamicComponent>(&*handle).is_some());
}

#[test]
fn executor_may_call_back_into_config_without_deadlock() {
    #[allow(clippy::unnecessary_wraps)]
    fn reentrant_executor(
        _ctx: &WorkContext,
        config: &HashMap<String, String>,
    ) -> Result<WorkOutput, WorkError> {
        // Receiving the map by value (cloned before the call) means the
        // executor observes a consistent snapshot without holding the lock.
        assert_eq!(config.get("k").map(String::as_str), Some("v"));
        Ok(WorkOutput::ok("ok"))
    }
    let comp = DynamicComponent::new("db.tool", Arc::new(reentrant_executor) as DynamicExecutor)
        .with_config(HashMap::from([("k".to_string(), "v".to_string())]));
    let ctx = WorkContext::default();
    // Would deadlock if execute() held the config lock across the call.
    let out = comp.execute(&ctx).unwrap();
    assert!(out.success);
    // Component remains usable afterwards (lock was released).
    assert_eq!(comp.get_field("k").unwrap(), "v");
}

/// Bypass-by-design pin: dynamic fields are runtime-defined free text —
/// `set_field` stores without coercion/bounds and `describe` emits the
/// `{type: "dynamic", config}` shape (never JSON-Schema). Static components
/// keep the derived schema path; the two shapes must not converge silently.
#[test]
fn dynamic_shape_is_marked_and_unvalidated() {
    let mut comp = DynamicComponent::new("db.tool", Arc::new(echo_executor) as DynamicExecutor)
        .with_field_keys(&["anything"]);
    // No coercion, no bounds: arbitrary text stores verbatim.
    comp.set_field("anything", "  not-a-number  ").unwrap();
    assert_eq!(comp.get_field("anything").unwrap(), "  not-a-number  ");
    let doc = comp.describe();
    assert_eq!(doc.get("type").and_then(|t| t.as_str()), Some("dynamic"));
    assert!(
        doc.get("properties").is_none(),
        "must not mimic JSON-Schema"
    );
}
