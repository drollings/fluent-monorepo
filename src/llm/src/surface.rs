//! One surface: GUI/CLI/REPL from the same schema.
//!
//! Thin adapters only — widgets, flags, and completions render from
//! `describe()`/`field_names()` and write via `set_field` + `validate()`.
//! No per-frontend schema copy exists to delete (this module is the first
//! and only surface mapping; adding a second copy would be the violation).

use serde_json::Value;

use crate::tool::ToolDescribe;

/// Widget descriptor: name plus the single JSON schema.
pub fn widget_spec(name: &str, item: &dyn ToolDescribe) -> Value {
    serde_json::json!({ "widget": name, "name": name, "schema": item.describe() })
}

/// CLI flags derived from field names (`--<field>`).
pub fn cli_flags(_name: &str, item: &dyn ToolDescribe) -> Vec<String> {
    item.field_names()
        .iter()
        .map(|field| format!("--{field}"))
        .collect()
}

/// REPL completions are the field names themselves.
pub fn repl_completions(item: &dyn ToolDescribe) -> Vec<String> {
    item.field_names().iter().map(ToString::to_string).collect()
}

/// Write through the shared surface (same `set_field` + `validate` path
/// every frontend uses); returns the typed validation message.
pub fn set_via_surface<T>(item: &mut T, field: &str, value: &str) -> Result<(), String>
where
    T: ToolDescribe + fluent_wvr::Validate,
{
    item.set_field(field, value)
        .map_err(|error| error.to_string())?;
    item.validate().map_err(|error| error.to_string())
}

#[cfg(test)]
#[path = "../tests/surface_parity.rs"]
mod tests;
