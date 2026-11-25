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

/// Default tuning tier: existing rows carry no tier and read as
/// tunable. Only an explicit `"confirm"` seals a query out of tuning
/// artifacts; the human audit populates confirm, never code.
fn default_tier() -> String {
    "diag".to_string()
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
    /// Tuning tier: `diag` (tunable, the default) or `confirm`
    /// (sealed — scored in confirm runs, never inspected while
    /// tuning). Populated by the human label audit, never by code.
    #[serde(default = "default_tier")]
    pub tier: String,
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

/// Filter goldens to one split plus one tier. Tier `"all"` disables
/// the tier predicate (legacy shape: every row scores); any other
/// tier must match exactly. Split still binds first, so heldout rows
/// never leak into tune runs through the tier flag.
#[must_use]
pub fn filter_goldens(goldens: &[GoldenQuery], split: &str, tier: &str) -> Vec<GoldenQuery> {
    goldens
        .iter()
        .filter(|q| q.split == split && (tier == "all" || q.tier == tier))
        .cloned()
        .collect()
}

/// Ids sealed out of tuning artifacts.
#[must_use]
pub fn confirm_ids(goldens: &[GoldenQuery]) -> Vec<String> {
    goldens
        .iter()
        .filter(|q| q.tier == "confirm")
        .map(|q| q.id.clone())
        .collect()
}

/// Tuning-artifact seal check: fail closed when any cited id is a
/// confirm query. Unknown ids are not confirm labels, so they never
/// fire — the check names sealed rows, it does not police the world.
pub fn check_tuning_artifact(ids: &[String], goldens: &[GoldenQuery]) -> Result<(), String> {
    let sealed: std::collections::HashSet<&str> = goldens
        .iter()
        .filter(|q| q.tier == "confirm")
        .map(|q| q.id.as_str())
        .collect();
    let leaked: Vec<&str> = ids
        .iter()
        .map(String::as_str)
        .filter(|id| sealed.contains(id))
        .collect();
    if leaked.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "tuning artifact cites sealed confirm queries: {}",
            leaked.join(", ")
        ))
    }
}

#[cfg(test)]
#[path = "../tests/golden.rs"]
mod tests;
