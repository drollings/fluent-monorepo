//! One surface: GUI/CLI/REPL from the same schema.
//!
//! Thin adapters only — widgets, flags, and completions render from
//! `describe()`/`field_names()` and write via `set_field` + `validate()`.
//! No per-frontend schema copy exists to delete (this module is the first
//! and only surface mapping; adding a second copy would be the violation).

use serde_json::Value;

use crate::tool::ToolDescribe;

/// Uniform CLI/REPL surface over any [`ToolDescribe`]: default methods so
/// every frontend shares one flag/completion derivation. The free
/// [`cli_flags`]/[`repl_completions`] functions below delegate here.
pub trait CliSurface: ToolDescribe {
    /// CLI flags derived from field names (`--<field>`).
    fn cli_flags(&self, _name: &str) -> Vec<String> {
        self.field_names()
            .iter()
            .map(|field| format!("--{field}"))
            .collect()
    }

    /// REPL completions are the field names themselves.
    fn repl_completions(&self) -> Vec<String> {
        self.field_names().iter().map(ToString::to_string).collect()
    }
}

impl<T: ToolDescribe + ?Sized> CliSurface for T {}

/// Widget descriptor: name plus the single JSON schema.
///
/// Field bounds travel inside `schema["properties"]` (the derived
/// `FieldSchema` minima/maxima serialize as JSON numbers, never strings),
/// so every frontend consumes the same bounds. `fields` repeats only the
/// `properties` map for widget renderers (single source: the stored
/// schema); `cli_flags`/`completions` are derived via
/// the shared helpers below so the three surfaces cannot drift.
pub fn widget_spec(name: &str, item: &dyn ToolDescribe) -> Value {
    let schema = item.describe();
    let fields = schema
        .get("properties")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let flags = cli_flags(name, item);
    let completions = repl_completions(item);
    serde_json::json!({
        "widget": name,
        "name": name,
        "schema": schema,
        "fields": fields,
        "cli_flags": flags,
        "completions": completions,
    })
}

/// Typed input specification for one field, derived from the JSON Schema
/// `describe()` output — the same single source the widget renderer and
/// the stringly [`cli_flags`] consume. CLI/REPL layers that need types,
/// bounds, and enums use this; `cli_flags` stays names-only for backward
/// compatibility.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldSpec {
    /// Field name (matches `field_names()` order source).
    pub name: String,
    /// JSON Schema type (`"string"`, `"integer"`, `"number"`, `"boolean"`).
    pub type_name: String,
    /// Listed in the schema `required` array.
    pub required: bool,
    /// Numeric lower bound, when the schema declares one.
    pub minimum: Option<f64>,
    /// Numeric upper bound, when the schema declares one.
    pub maximum: Option<f64>,
    /// Allowed values, when the schema declares an `enum`.
    pub enum_values: Vec<String>,
    /// Human description from the `#[field(desc)]` attribute.
    pub description: String,
}

fn spec_string(props: Option<&serde_json::Map<String, Value>>, key: &str) -> String {
    props
        .and_then(|map| map.get(key))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn spec_number(props: Option<&serde_json::Map<String, Value>>, key: &str) -> Option<f64> {
    props
        .and_then(|map| map.get(key))
        .and_then(serde_json::Value::as_f64)
}

/// Typed specs for every field, derived from `describe()` (single source).
/// Order follows `field_names()` so positional renderers stay aligned.
#[must_use]
pub fn cli_spec(item: &dyn ToolDescribe) -> Vec<FieldSpec> {
    let schema = item.describe();
    let properties = schema
        .get("properties")
        .and_then(serde_json::Value::as_object);
    let required: Vec<&str> = schema
        .get("required")
        .and_then(serde_json::Value::as_array)
        .map(|list| list.iter().filter_map(serde_json::Value::as_str).collect())
        .unwrap_or_default();
    item.field_names()
        .iter()
        .map(|field| {
            let props = properties
                .and_then(|map| map.get(*field))
                .and_then(serde_json::Value::as_object);
            let enum_values = props
                .and_then(|map| map.get("enum"))
                .and_then(serde_json::Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(|value| {
                            value
                                .as_str()
                                .map(str::to_string)
                                .or_else(|| Some(value.to_string()))
                        })
                        .collect()
                })
                .unwrap_or_default();
            FieldSpec {
                name: (*field).to_string(),
                type_name: {
                    let raw = spec_string(props, "type");
                    if raw.is_empty() {
                        "string".to_string()
                    } else {
                        raw
                    }
                },
                required: required.contains(field),
                minimum: spec_number(props, "minimum"),
                maximum: spec_number(props, "maximum"),
                enum_values,
                description: spec_string(props, "description"),
            }
        })
        .collect()
}

/// CLI flags derived from field names (`--<field>`; delegates to [`CliSurface`]).
pub fn cli_flags(name: &str, item: &dyn ToolDescribe) -> Vec<String> {
    CliSurface::cli_flags(item, name)
}

/// REPL completions are the field names themselves (delegates to [`CliSurface`]).
pub fn repl_completions(item: &dyn ToolDescribe) -> Vec<String> {
    CliSurface::repl_completions(item)
}

/// Write through the shared surface (same `set_field` + `validate` path
/// every frontend uses); returns the typed validation message.
pub fn set_via_surface<T>(item: &mut T, field: &str, value: &str) -> Result<(), String>
where
    T: ToolDescribe + fluent_wvr::WvrValidate,
{
    item.set_field(field, value)
        .map_err(|error| error.to_string())?;
    item.validate().map_err(|error| error.to_string())
}

#[cfg(test)]
#[path = "../tests/surface_parity.rs"]
mod tests;
