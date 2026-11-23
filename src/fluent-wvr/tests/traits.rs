#![allow(unused_imports)]
use fluent_wvr::prelude::*;
#[allow(unused_imports)]
use fluent_wvr::traits::*;
use fluent_wvr::{FieldError, WvrComponent, WvrDescribable, WvrFieldAccess, WvrWorkUnit};
use std::sync::Arc;

#[test]
fn field_error_display_variants() {
    assert_eq!(
        format!("{}", FieldError::NotFound("x".into())),
        "field not found: x"
    );
    assert_eq!(
        format!("{}", FieldError::parse("f", "bad")),
        "field parse error on f: bad"
    );
    assert_eq!(
        format!("{}", FieldError::constraint("f", "too big")),
        "constraint violation on f: too big"
    );
    assert_eq!(
        format!("{}", FieldError::ReadOnly("port".into(), "shared".into())),
        "field \"port\" is read-only on a shared Arc: shared"
    );
}

#[test]
fn field_error_equality_and_partial_eq() {
    assert_eq!(
        FieldError::NotFound("a".into()),
        FieldError::NotFound("a".into())
    );
    assert_ne!(
        FieldError::NotFound("a".into()),
        FieldError::NotFound("b".into())
    );
    assert_ne!(
        FieldError::parse("f", "p"),
        FieldError::constraint("f", "p")
    );
}

#[test]
fn field_schema_serde_round_trip() {
    let schema = FieldSchema {
        name: "port".into(),
        type_name: "u16".into(),
        description: Some("listen port".into()),
        min: Some(1.0),
        max: Some(65535.0),
        min_raw: Some("1".into()),
        max_raw: Some("65535".into()),
        required: true,
        format: Some("duration".into()),
        max_len: Some(10),
        sanitize: Some("trim,lowercase".into()),
        pattern: Some("http".into()),
        coerce: Some("trim,strip_quotes".into()),
        parse: Some("number".into()),
        axis: None,
        visible_when: None,
        items: None,
        fixed: false,
    };
    let back: FieldSchema =
        serde_json::from_str(&serde_json::to_string(&schema).expect("serialize"))
            .expect("round trip");
    assert_eq!(back.name, "port");
    assert_eq!(back.coerce.as_deref(), Some("trim,strip_quotes"));
    assert_eq!(back.parse.as_deref(), Some("number"));
}

#[test]
fn field_schema_defaults_coerce_and_parse() {
    // `coerce`/`parse` default to None so older schema JSON round-trips.
    let json = r#"{"name":"p","type_name":"u16","required":true}"#;
    let schema: FieldSchema = serde_json::from_str(json).expect("deserialize");
    assert_eq!(schema.coerce, None);
    assert_eq!(schema.parse, None);
    assert!(schema.required);
}

#[test]
fn wvr_component_downcast_round_trip() {
    let unit = fluent_wvr::test_support::MockUnit::ok("mock");
    let mut comp: Arc<dyn WvrComponent> = Arc::new(unit);
    assert!(wvr_component_downcast_ref::<fluent_wvr::test_support::MockUnit>(&*comp).is_some());
    assert!(wvr_component_downcast_ref::<String>(&*comp).is_none());
    // Mutable downcast works when the Arc is exclusively owned.
    assert!(wvr_component_downcast_mut::<fluent_wvr::test_support::MockUnit>(&mut comp).is_some());
}

#[test]
fn arc_component_ext_mutability() {
    let unit = fluent_wvr::test_support::MockUnit::ok("mock");
    let mut arc: Arc<dyn WvrComponent> = Arc::new(unit);
    // Exclusive ownership: mutable access is available.
    assert!(arc.try_as_any_mut().is_some());
    // Shared: no mutable access.
    let mut shared = Arc::clone(&arc);
    assert!(shared.try_as_any_mut().is_none());
}
