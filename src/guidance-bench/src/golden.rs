//! Golden query set types (§6.3): versioned JSONL, schema-validated.

/// One graded relevant document: path plus optional range/grade.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct RelevantDoc {
    /// Workspace-relative path.
    pub path: String,
    /// 1-based inclusive `[start, end]` range, when graded at span level.
    #[serde(default)]
    pub range: Option<(u32, u32)>,
    /// Graded relevance: 2 = primary, 1 = secondary.
    #[serde(default = "default_grade")]
    pub grade: u32,
}

fn default_grade() -> u32 {
    2
}

/// One golden query: the frozen, labeled unit of measurement.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct GoldenQuery {
    /// Stable id (`<class>-<nnn>`).
    pub id: String,
    /// Query text, run verbatim.
    pub query: String,
    /// Query class (§6.3 taxonomy).
    pub class: String,
    /// Owning KB.
    pub kb: String,
    /// KB kind (`code`, `doc-store`, `federated`).
    pub kb_kind: String,
    /// Graded relevant set (empty for control/negative queries).
    #[serde(default)]
    pub relevant: Vec<RelevantDoc>,
    /// Tune (`dev`) or heldout (`test`) split.
    pub split: String,
    /// True for must-abstain controls.
    #[serde(default)]
    pub control: bool,
}

impl GoldenQuery {
    /// Parse one JSONL line.
    pub fn parse_line(line: &str) -> Result<Self, String> {
        serde_json::from_str(line).map_err(|e| format!("parse golden: {e}"))
    }

    /// Load a whole JSONL file, skipping blank lines.
    pub fn load_jsonl(path: &std::path::Path) -> Result<Vec<Self>, String> {
        let text =
            std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        text.lines()
            .filter(|line| !line.trim().is_empty())
            .map(Self::parse_line)
            .collect()
    }
}

#[cfg(test)]
#[path = "../tests/golden.rs"]
mod tests;
