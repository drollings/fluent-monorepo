//! Versioned `StackSpec` descriptor (§8.1): one implementation per seam
//! plus generation markers. Validation here is structural (required
//! seams, known lanes); JSON-Schema conformance is checked by
//! `bench/schemas/stack_spec.schema.json` at the CLI boundary.

use std::collections::BTreeMap;

/// Required seam names (§8.3): every stack wires each one explicitly.
pub const REQUIRED_SEAMS: &[&str] = &[
    "change_detector",
    "chunker",
    "code_analyzer",
    "prose_analyzer",
    "contextualizer",
    "lexical_index",
    "vector_index",
    "embedder",
    "nlp_frame_layer",
    "symbol_link_graph",
    "query_router",
    "fusion",
    "reranker",
    "expansion",
    "deduper",
    "calibrator",
    "overlay",
    "output_mode",
    "grounding_verifier",
    "staleness",
    "kb_registry",
];

/// One seam selection: implementation name plus opaque params.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct SeamConfig {
    /// Implementation id (e.g. `sqlite-fts5-weighted-bm25f`).
    #[serde(rename = "impl")]
    pub impl_name: String,
    /// Opaque per-impl params.
    #[serde(default)]
    pub params: serde_json::Value,
}

/// A DAG-compiled KB stack descriptor plus its full/degraded lanes.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct StackSpec {
    /// Schema version (currently 1).
    pub schema_ver: u32,
    /// Stack name (`stacks/<name>.json`).
    pub name: String,
    /// Human description.
    #[serde(default)]
    pub description: String,
    /// Lanes this stack ships (`full`, `degraded`, or both).
    pub lanes: Vec<String>,
    /// One entry per required seam.
    pub seams: BTreeMap<String, SeamConfig>,
    /// Generation markers (schema/analyzer/model/dims/quant).
    pub generation: serde_json::Value,
}

impl StackSpec {
    /// Load from a JSON file on disk.
    pub fn load(path: &std::path::Path) -> Result<Self, String> {
        let text =
            std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        Self::parse(&text)
    }

    /// Parse from a JSON string.
    pub fn parse(text: &str) -> Result<Self, String> {
        serde_json::from_str(text).map_err(|e| format!("parse StackSpec: {e}"))
    }

    /// Structural validation: schema version, lanes, and every seam.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_ver != 1 {
            return Err(format!("unsupported schema_ver {}", self.schema_ver));
        }
        if self.name.is_empty() {
            return Err("stack name is empty".to_string());
        }
        if self.lanes.is_empty() {
            return Err("stack has no lanes".to_string());
        }
        for lane in &self.lanes {
            if lane != "full" && lane != "degraded" {
                return Err(format!("unknown lane {lane}"));
            }
        }
        for seam in REQUIRED_SEAMS {
            match self.seams.get(*seam) {
                None => return Err(format!("missing seam {seam}")),
                Some(cfg) if cfg.impl_name.is_empty() => {
                    return Err(format!("seam {seam} has empty impl"));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "../tests/stack_spec.rs"]
mod tests;
