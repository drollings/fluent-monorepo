//! Read-only tool/MCP lookup from uniform metadata.
//!
//! Schemas come only from `Describable::describe`; execution stays on
//! existing `Component`/`WorkUnit` paths (this module never executes).

use std::collections::HashMap;

use fluent_wvr::{Describable, FieldAccess};

/// Unknown tool name.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ToolError {
    #[error("unknown tool: {0}")]
    Unknown(String),
}

/// Combined metadata surface for tool lookup (one trait, not two).
pub trait ToolDescribe: FieldAccess + Describable {}

impl<T: FieldAccess + Describable> ToolDescribe for T {}

/// Read-only registry: name → JSON schema.
#[derive(Debug, Default, Clone)]
pub struct ToolCatalog {
    tools: HashMap<String, serde_json::Value>,
}

impl ToolCatalog {
    /// Build from `describe()` outputs only (no execution wiring).
    pub fn from_describables(items: &[(&str, &dyn ToolDescribe)]) -> Self {
        let mut tools = HashMap::new();
        for (name, item) in items {
            let _ = item.field_names();
            tools.insert((*name).to_string(), item.describe());
        }
        Self { tools }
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

#[cfg(test)]
#[path = "../tests/tool_lookup.rs"]
mod tests;
