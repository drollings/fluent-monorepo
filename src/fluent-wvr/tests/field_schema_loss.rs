//! Loss contract: `FieldSchema` is the validation-wire subset of `describe()`.
//!
//! `describe()` is the UI spec carrier: display hints (`x-tab`, `x-group`,
//! `x-tooltip`, `x-step`, `x-inline`, `x-axis`, `x-visible-when`) and live
//! `enum` lists (from `variants = "..."`) ride the property schemas.
//! `FieldSchema` (via [`WvrSchemaProvider`](fluent_wvr::WvrSchemaProvider))
//! deliberately carries only the validation wire (bounds, formats,
//! coercion, parse, visibility, items) — it has no display-hint or enum
//! slots. This test pins the divergence in both directions so drift in
//! either surface fails loudly: UI-only keys must stay in `describe()`
//! and stay out of `FieldSchema`.

use fluent_wvr::{WvrDescribable, WvrFieldAccess, WvrSchemaProvider};

fn kind_options() -> Vec<String> {
    vec!["a".to_string(), "b".to_string()]
}

#[derive(fluent_wvr::FieldAccess, fluent_wvr::Describable)]
#[allow(dead_code)]
struct Hinted {
    #[field(
        desc = "Dial",
        min = 0,
        max = 10,
        tab = "inputs",
        group = "Tuning",
        tooltip = "Turn it",
        step = 1,
        variants = "kind_options"
    )]
    dial: u32,
}

fn hinted() -> Hinted {
    Hinted { dial: 5 }
}

/// UI-only keys live in `describe()` and only there.
#[test]
fn describe_carries_display_hints_and_enum() {
    let schema = hinted().describe();
    let prop = &schema["properties"]["dial"];
    assert_eq!(prop["x-tab"], serde_json::json!("inputs"));
    assert_eq!(prop["x-group"], serde_json::json!("Tuning"));
    assert_eq!(prop["x-tooltip"], serde_json::json!("Turn it"));
    assert!(prop["x-step"].is_number(), "x-step must be numeric");
    assert_eq!(
        prop["enum"],
        serde_json::json!(["a", "b"]),
        "variants fn must render the live enum",
    );
    assert_eq!(prop["minimum"].as_f64(), Some(0.0));
    assert_eq!(prop["maximum"].as_f64(), Some(10.0));
}

/// `FieldSchema` carries the validation wire only: bounds yes, display
/// hints and enums no. If a hint slot is ever added to `FieldSchema`,
/// update this allowlist deliberately — never silently.
#[test]
fn field_schema_carries_bounds_not_display_hints() {
    let schemas = hinted().schema();
    assert_eq!(schemas.len(), 1);
    let entry = &schemas[0];
    assert_eq!(entry.name, "dial");
    assert_eq!(entry.min, Some(0.0));
    assert_eq!(entry.max, Some(10.0));
    let json = serde_json::to_value(entry).expect("FieldSchema serializes");
    let object = json.as_object().expect("schema object");
    for hint in [
        "x-tab",
        "x-group",
        "x-tooltip",
        "x-step",
        "x-inline",
        "x-axis",
        "x-visible-when",
        "enum",
        "variants",
        "tab",
        "group",
        "tooltip",
    ] {
        assert!(
            !object.contains_key(hint),
            "`FieldSchema` must not grow a `{hint}` slot silently",
        );
    }
}

/// The two surfaces agree on field membership: every `field_names` entry
/// has both a `describe()` property and a `FieldSchema` row.
#[test]
fn both_surfaces_cover_the_same_fields() {
    let item = hinted();
    let mut described: Vec<String> = item.describe()["properties"]
        .as_object()
        .expect("properties")
        .keys()
        .cloned()
        .collect();
    described.sort();
    let mut listed: Vec<String> = item.field_names().iter().map(ToString::to_string).collect();
    listed.sort();
    assert_eq!(described, listed);
    let rows: Vec<String> = item.schema().iter().map(|row| row.name.clone()).collect();
    assert_eq!(rows, listed);
}
