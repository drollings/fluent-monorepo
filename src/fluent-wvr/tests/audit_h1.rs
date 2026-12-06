//! AUDIT-H1: shared-handle mutation inconsistency.
//! Desired behavior: exclusive vs shared set_field, adapter override validation.
//! Characterization tests pin current behavior; desired tests marked #[ignore].

use fluent_wvr::prelude::*;
use fluent_wvr::{FieldError, WvrComponent, WvrFieldAccess};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(fluent_wvr::FieldAccess, fluent_wvr::Describable)]
struct AuditPort {
    #[field(desc = "port", min = 1, max = 65535)]
    port: u16,
}

impl WvrWorkUnit for AuditPort {
    fn name(&self) -> &str {
        "audit_port"
    }
    fn depends(&self) -> &[ArcIntern<str>] {
        &[]
    }
    fn provides(&self) -> &[ArcIntern<str>] {
        &[]
    }
    fn execute(&self, _ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        Ok(WorkOutput::ok(format!("port={}", self.port)))
    }
}
fluent_wvr::impl_wvr_component!(AuditPort);

#[test]
fn h1a_exclusive_set_field_validates() {
    let mut c = AuditPort { port: 8079 };
    // valid
    c.set_field("port", "9000").unwrap();
    assert_eq!(c.port, 9000);
    // invalid below min
    let err = c.set_field("port", "0").unwrap_err();
    assert!(matches!(err, FieldError::Constraint { .. }), "got {err:?}");
    // value unchanged after rejected write
    assert_eq!(c.port, 9000);
}

#[test]
fn h1a_shared_arc_set_field_is_readonly() {
    let arc: Arc<dyn WvrComponent> = Arc::new(AuditPort { port: 8079 });
    let _clone = Arc::clone(&arc);
    let mut arc_mut = arc;
    match arc_mut.set_field("port", "9000") {
        Err(FieldError::ReadOnly(_, _)) => {}
        other => panic!("expected ReadOnly, got {other:?}"),
    }
}

/// Fail-closed H1b: over a shared inner the adapter cannot validate (no
/// exclusive access), so it returns `ReadOnly` without storing — mirroring
/// the `Arc<dyn WvrComponent>` blanket impl. Exclusive inners still validate
/// (see the test below).
#[test]
fn h1b_adapter_shared_invalid_must_err_desired() {
    let inner: Arc<dyn WvrComponent> = Arc::new(AuditPort { port: 8079 });
    let _clone = Arc::clone(&inner);
    let mut adapter = ComponentAdapter::new(inner);
    let err = adapter.set_field("port", "0").unwrap_err();
    assert!(
        matches!(err, FieldError::ReadOnly(_, _)),
        "shared adapter write must fail closed, got {err:?}"
    );
    // override must NOT be stored
    assert_eq!(adapter.get_field("port").unwrap(), "8079");
}

#[test]
fn h1b_adapter_exclusive_validates_and_stores() {
    // exclusive inner (count==1): validates via inner, then stores
    let inner: Arc<dyn WvrComponent> = Arc::new(AuditPort { port: 8079 });
    let mut adapter = ComponentAdapter::new(inner);
    adapter.set_field("port", "9000").unwrap();
    assert_eq!(adapter.get_field("port").unwrap(), "9000");
    let err = adapter.set_field("port", "99999").unwrap_err();
    // 99999 > max 65535 -> Constraint (via f64 bound check); must NOT store
    assert!(matches!(err, FieldError::Constraint { .. }), "got {err:?}");
    assert_eq!(adapter.get_field("port").unwrap(), "9000");
}

/// Shared inner, *valid* value: still `Err(ReadOnly)`, nothing stored.
/// A valid value must not fork the source of truth either.
#[test]
fn h1b_adapter_shared_valid_still_readonly_no_store() {
    let inner: Arc<dyn WvrComponent> = Arc::new(AuditPort { port: 8079 });
    let _clone = Arc::clone(&inner); // strong count >= 2 -> Arc::get_mut fails
    let mut adapter = ComponentAdapter::new(inner);
    match adapter.set_field("port", "9000") {
        Err(FieldError::ReadOnly(_, _)) => {}
        other => panic!("expected ReadOnly, got {other:?}"),
    }
    // No override stored: get_field falls through to the inner value.
    assert_eq!(adapter.get_field("port").unwrap(), "8079");
}

/// Control: the explicit `with_field_overrides` builder remains the
/// deliberate unchecked path, even over a shared inner.
#[test]
fn h1b_with_field_overrides_builder_stays_unchecked_bypass() {
    let inner: Arc<dyn WvrComponent> = Arc::new(AuditPort { port: 8079 });
    let _clone = Arc::clone(&inner);
    let adapter = ComponentAdapter::new(inner)
        .with_field_overrides(HashMap::from([("port".to_string(), "0".to_string())]));
    // Shape assert: the override stores without validation (exact stored
    // spelling is a quirk, freed for future tightening).
    assert!(
        adapter.get_field("port").is_ok(),
        "bypass stores the override unchecked"
    );
    // The bypass is explicit: execution still sees the inner value.
    let out = adapter.execute(&WorkContext::default()).unwrap();
    assert!(
        out.message.contains("8079"),
        "bypass stores the override; execute reads the inner: {}",
        out.message
    );
}

/// A field whose setter canonicalizes: input spelling differs from the
/// stored result, so an override echo is observable.
#[derive(fluent_wvr::FieldAccess, fluent_wvr::Describable)]
struct AuditLabel {
    #[field(
        desc = "display name",
        coerce = "trim",
        sanitize = "lowercase",
        max_len = 32
    )]
    name: String,
}

impl WvrWorkUnit for AuditLabel {
    fn name(&self) -> &str {
        "audit_label"
    }
    fn depends(&self) -> &[ArcIntern<str>] {
        &[]
    }
    fn provides(&self) -> &[ArcIntern<str>] {
        &[]
    }
    fn execute(&self, _ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        Ok(WorkOutput::ok(format!("name={}", self.name)))
    }
}
fluent_wvr::impl_wvr_component!(AuditLabel);

/// A validated adapter write is executable config, not display text: reads
/// must return the inner's canonical result, not the input spelling.
#[test]
fn h1c_adapter_write_reads_back_canonical_not_input_spelling() {
    let inner: Arc<dyn WvrComponent> = Arc::new(AuditLabel {
        name: "init".to_string(),
    });
    let mut adapter = ComponentAdapter::new(inner);
    adapter.set_field("name", "  ALICE  ").unwrap();
    assert_eq!(
        adapter.get_field("name").unwrap(),
        "alice",
        "canonical readback must differ from the input spelling"
    );
}

/// A rejected write must leave the prior overlay intact: neither the
/// explicit display value nor the inner value may change.
#[test]
fn h1c_adapter_invalid_write_keeps_value_and_overlay() {
    let inner: Arc<dyn WvrComponent> = Arc::new(AuditLabel {
        name: "init".to_string(),
    });
    let mut adapter = ComponentAdapter::new(inner)
        .with_field_overrides(HashMap::from([("name".to_string(), "Shown".to_string())]));
    let too_long = "x".repeat(40);
    let err = adapter.set_field("name", &too_long).unwrap_err();
    assert!(
        matches!(err, FieldError::Constraint { .. }),
        "over-long input must fail validation, got {err:?}"
    );
    assert_eq!(
        adapter.get_field("name").unwrap(),
        "Shown",
        "rejected write leaves the prior overlay intact"
    );
    let out = adapter.execute(&WorkContext::default()).unwrap();
    assert!(
        out.message.contains("name=init"),
        "rejected write leaves the inner value intact: {}",
        out.message
    );
}

/// Over a shared inner the adapter cannot validate, so it stays `ReadOnly`
/// and the explicit overlay keeps serving display reads.
#[test]
fn h1c_adapter_shared_inner_refusal_preserves_overlay() {
    let inner: Arc<dyn WvrComponent> = Arc::new(AuditLabel {
        name: "init".to_string(),
    });
    let _clone = Arc::clone(&inner);
    let mut adapter = ComponentAdapter::new(inner)
        .with_field_overrides(HashMap::from([("name".to_string(), "Shown".to_string())]));
    match adapter.set_field("name", "alice") {
        Err(FieldError::ReadOnly(_, _)) => {}
        other => panic!("expected ReadOnly, got {other:?}"),
    }
    assert_eq!(
        adapter.get_field("name").unwrap(),
        "Shown",
        "overlay intact after shared-inner refusal"
    );
}

/// Display-override parity for the canonicalizing field: `get_field`
/// serves the explicit display spelling while `execute` reads the inner.
#[test]
fn h1c_display_override_visible_in_get_invisible_in_execute() {
    let inner: Arc<dyn WvrComponent> = Arc::new(AuditLabel {
        name: "alice".to_string(),
    });
    let adapter = ComponentAdapter::new(inner)
        .with_field_overrides(HashMap::from([("name".to_string(), "Pretty".to_string())]));
    assert_eq!(adapter.get_field("name").unwrap(), "Pretty");
    let out = adapter.execute(&WorkContext::default()).unwrap();
    assert!(
        out.message.contains("name=alice"),
        "override is display-only; execute reads the inner: {}",
        out.message
    );
}
