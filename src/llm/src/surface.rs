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
    T: ToolDescribe + fluent_wvr::Validate,
{
    item.set_field(field, value)
        .map_err(|error| error.to_string())?;
    item.validate().map_err(|error| error.to_string())
}

#[cfg(test)]
#[path = "../tests/surface_parity.rs"]
mod tests;
