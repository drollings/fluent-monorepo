//! Read-only tool/MCP lookup from uniform metadata.
//!
//! Schemas come only from `WvrDescribable::describe`; execution stays on
//! existing `WvrComponent`/`WvrWorkUnit` paths (this module never executes).

use std::collections::HashMap;

use fluent_wvr::{WvrDescribable, WvrFieldAccess};

/// Unknown tool name.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ToolError {
    #[error("unknown tool: {0}")]
    Unknown(String),
}

/// Combined metadata surface for tool lookup (one trait, not two).
pub trait ToolDescribe: WvrFieldAccess + WvrDescribable {}

impl<T: WvrFieldAccess + WvrDescribable> ToolDescribe for T {}

/// Read-only registry: name → JSON schema plus stored field names.
#[derive(Debug, Default, Clone)]
pub struct ToolCatalog {
    tools: HashMap<String, serde_json::Value>,
    fields: HashMap<String, Vec<String>>,
}

impl ToolCatalog {
    /// Build from `describe()` outputs only (no execution wiring). Every
    /// entry must expose at least one field; the stored field list keeps the
    /// `field_names()` contract observable without re-querying the source.
    pub fn from_describables(items: &[(&str, &dyn ToolDescribe)]) -> Self {
        let mut tools = HashMap::new();
        let mut fields = HashMap::new();
        for (name, item) in items {
            let names = item.field_names();
            assert!(
                !names.is_empty(),
                "tool {name} must expose at least one field"
            );
            tools.insert((*name).to_string(), item.describe());
            fields.insert(
                (*name).to_string(),
                names.iter().map(ToString::to_string).collect(),
            );
        }
        Self { tools, fields }
    }

    /// Stored field names for one tool (additive; lookup/list shapes below
    /// are unchanged). Derived from the stored schema's `properties` keys
    /// and cross-checked against the memoized `fields` cache.
    pub fn stored_field_names(&self, name: &str) -> Option<&[String]> {
        let cached = self.fields.get(name)?;
        if let Some(derived) = self.schema_field_names(name) {
            debug_assert_eq!(
                cached, &derived,
                "fields cache must equal schema properties keys for tool {name}"
            );
        }
        Some(cached.as_slice())
    }

    /// Field names derived from the stored schema's `properties` keys
    /// (single source of truth: [`WvrDescribable::describe`] output).
    pub fn schema_field_names(&self, name: &str) -> Option<Vec<String>> {
        let schema = self.tools.get(name)?;
        let props = schema.get("properties")?.as_object()?;
        let mut names: Vec<String> = props.keys().cloned().collect();
        names.sort();
        Some(names)
    }

    /// Schema for one tool (task-value lookup, never confidence).
    pub fn lookup(&self, name: &str) -> Result<&serde_json::Value, ToolError> {
        self.tools
            .get(name)
            .ok_or_else(|| ToolError::Unknown(name.to_string()))
    }

    /// MCP `list_tools` shape: `[{name, inputSchema}]`.
    pub fn list_tools(&self) -> serde_json::Value {
        let mut entries: Vec<serde_json::Value> = self
            .tools
            .iter()
            .map(|(name, schema)| serde_json::json!({"name": name, "inputSchema": schema}))
            .collect();
        entries.sort_by(|left, right| {
            left.get("name")
                .and_then(|name| name.as_str())
                .cmp(&right.get("name").and_then(|name| name.as_str()))
        });
        serde_json::Value::Array(entries)
    }
}

#[cfg(all(test, feature = "local-inference"))]
#[path = "../tests/tool_lookup.rs"]
mod tests;
