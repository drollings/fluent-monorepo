use bon::Builder;

use crate::client::{strip_think_block, LlmClient};
use crate::LlmConfig;

/// Trait for task decomposition — splits a query into subtasks.
///
/// Implemented by `LocalDecomposer` (LLM-backed) and test stubs.
pub trait Decomposer: Send + Sync {
    fn decompose(&self, task: &str) -> Vec<String>;
}

#[derive(Debug, Clone, Builder)]
pub struct DecomposerConfig {
    pub llm: LlmConfig,
    #[builder(default = 5)]
    pub max_subtasks: usize,
    #[builder(default = 2)]
    pub max_depth: u8,
}

pub struct LocalDecomposer {
    pub config: DecomposerConfig,
}

impl Decomposer for LocalDecomposer {
    fn decompose(&self, task: &str) -> Vec<String> {
        // Recursion guard: this calls the *inherent* method `decompose_into`
        // (not `decompose`) so the trait dispatch cannot self-loop.
        self.decompose_into(task)
    }
}

const SYSTEM_PROMPT: &str = r#"You are a task planner. Given a user query, decompose it into at most 5
concrete, ordered sub-tasks. Reply with ONLY a JSON array of strings, no
preamble, no explanation. Example:
["Find relevant documents","Filter by date","Summarize results"]"#;

impl LocalDecomposer {
    pub fn new(config: DecomposerConfig) -> Self {
        Self { config }
    }

    pub fn decompose_into(&self, task: &str) -> Vec<String> {
        let client = LlmClient::with_config(self.config.llm.clone());
        let messages = vec![
            crate::ChatMessage {
                role: "system".into(),
                content: SYSTEM_PROMPT.to_string(),
            },
            crate::ChatMessage {
                role: "user".into(),
                content: task.to_string(),
            },
        ];

        let Ok(raw) = client.chat_complete(&messages) else {
            return vec![task.to_string()];
        };

        coerce_plan(task, &raw, self.config.max_subtasks)
    }
}

/// Pure plan coercion: think-strip then fenced-only parse. Direct arrays
/// (`Pristine`) and fenced arrays (````json [...]```` → `Recovered`)
/// become plans; bare prose-embedded arrays reject to `[task]` so
/// attacker-controlled text cannot steer decomposition. Single home so the
/// production path and tests cannot drift.
///
/// Always uses [`ParsePolicy::StrictFenced`]: the injection guard is the
/// policy choice, not an accident of which parse helper happened to be
/// called. Use [`parse_json_array_with_policy`] with
/// [`ParsePolicy::Tolerant`] only for non-decomposition callers (rerankers
/// etc.) where prose recovery is safe.
fn coerce_plan(task: &str, raw: &str, limit: usize) -> Vec<String> {
    let stripped = strip_think_block(raw);
    match parse_json_array_with_policy(&stripped, limit, ParsePolicy::StrictFenced) {
        Ok((tasks, JsonRecovery::Pristine)) => tasks,
        Ok((tasks, JsonRecovery::Recovered)) => {
            tracing::debug!(
                task_len = task.len(),
                subtasks = tasks.len(),
                "decomposer recovered fenced plan"
            );
            tasks
        }
        Err(_) => vec![task.to_string()],
    }
}

/// Legacy shape gate: `true` when `text` is not a bracket-wrapped array.
/// Test-only shape oracle for unit tests; the production path no longer uses it —
/// `coerce_plan` lets the tolerant parser decide, so fenced/prose plans
/// recover instead of short-circuiting to `[task]`.
#[cfg(test)]
fn is_malformed_json_array(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return true;
    }
    if !t.starts_with('[') {
        return true;
    }
    if !t.ends_with(']') {
        return true;
    }
    false
}

#[cfg(test)]
fn parse_json_array(text: &str, limit: usize) -> Result<Vec<String>, String> {
    parse_json_array_with_recovery(text, limit).map(|(tasks, _)| tasks)
}

/// Tolerant parse with recovery visibility: `Pristine` when the input
/// parsed directly, `Recovered` when fence-strip / first-value extract /
/// repair healed it. The strict shape checks below still reject
/// non-arrays, empty arrays, and non-string entries either way — recovery
/// never invents tasks, it only salvages fenced or prose-wrapped plans.
/// `coerce_plan` matches on the flag for debug telemetry; `parse_json_array`
/// keeps the plain shape for callers that don't.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonRecovery {
    Pristine,
    Recovered,
}

/// Decomposition parse policy: which recovery pipeline may run.
///
/// - `StrictFenced`: direct arrays + markdown-fenced arrays only; bare
///   prose-embedded arrays reject. The injection guard for task
///   decomposition (`coerce_plan`).
/// - `Tolerant`: full recovery (direct → fence-strip → first-value
///   extract → repair) for non-decomposition callers where prose healing
///   is safe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParsePolicy {
    StrictFenced,
    Tolerant,
}

/// Policy-dispatched array parse: `StrictFenced` delegates to
/// [`parse_json_array_fenced`], `Tolerant` to
/// [`parse_json_array_with_recovery`]. Single dispatch home so policy
/// selection cannot drift per call site.
pub fn parse_json_array_with_policy(
    text: &str,
    limit: usize,
    policy: ParsePolicy,
) -> Result<(Vec<String>, JsonRecovery), String> {
    match policy {
        ParsePolicy::StrictFenced => parse_json_array_fenced(text, limit),
        ParsePolicy::Tolerant => parse_json_array_with_recovery(text, limit),
    }
}

/// Generic tolerant array parse (direct → fence-strip → first-value → repair).
/// Test oracle for the broad pipeline; production decomposition uses
/// [`parse_json_array_fenced`]. Kept for telemetry comparisons, not dead.
#[allow(dead_code)]
pub(crate) fn parse_json_array_with_recovery(
    text: &str,
    limit: usize,
) -> Result<(Vec<String>, JsonRecovery), String> {
    // Fast path first so pristine inputs skip every recovery step.
    let direct: Result<serde_json::Value, _> = serde_json::from_str(text);
    let (parsed, recovery) = if let Ok(value) = direct {
        (value, JsonRecovery::Pristine)
    } else {
        // Tolerant pipeline (fence-strip → first-value extract → repair).
        let parsed =
            crate::parse::parse_json_response(text).map_err(|e| format!("json parse: {e:?}"))?;
        (parsed, JsonRecovery::Recovered)
    };
    let serde_json::Value::Array(ref arr) = parsed else {
        return Err("not an array".into());
    };
    if arr.is_empty() {
        return Err("empty array".into());
    }
    let count = arr.len().min(limit);
    let mut result = Vec::with_capacity(count);
    for item in arr.iter().take(count) {
        match item {
            serde_json::Value::String(s) => result.push(s.clone()),
            _ => return Err("not a string array".into()),
        }
    }
    Ok((result, recovery))
}

/// Fenced-only array parse for task decomposition: direct arrays parse as
/// `Pristine`; markdown-fenced arrays (```json [...]```, with or without
/// surrounding prose) parse as `Recovered`. Bare prose-embedded arrays
/// without a fence reject — the injection guard that keeps
/// attacker-controlled text from steering `coerce_plan`.
pub(crate) fn parse_json_array_fenced(
    text: &str,
    limit: usize,
) -> Result<(Vec<String>, JsonRecovery), String> {
    // Fast path: pristine direct array.
    if let Ok(serde_json::Value::Array(arr)) = serde_json::from_str::<serde_json::Value>(text) {
        return validate_string_array(&arr, limit).map(|tasks| (tasks, JsonRecovery::Pristine));
    }
    // Fenced path only: require a ``` marker, then parse the fenced span.
    if !text.contains("```") {
        return Err("no fenced array".into());
    }
    let cleaned = crate::parse::strip_json_fence(text);
    // `strip_json_fence` handles bare fences; for prose-wrapped fences
    // extract the first fenced span explicitly.
    let candidate: String = if cleaned == text.trim() {
        extract_fenced_span(text).ok_or("no fenced array")?
    } else {
        cleaned.to_owned()
    };
    // Additive tolerant fallback (still fence-gated): heal malformations
    // inside the fence via the shared `parse_typed` codec (fence-strip →
    // extract → repair → deserialize). Bare prose without a fence never
    // reaches here, so the injection guard holds. `decode_boundary_typed`
    // is the object-shape codec (needs `WvrFieldAccess`); string arrays compose
    // the `parse_typed` codec instead (DRY without a type mismatch).
    let parsed: serde_json::Value = if let Ok(value) = serde_json::from_str(candidate.trim()) {
        value
    } else if let Ok(tasks) =
        crate::parse::parse_typed::<Vec<String>>(&candidate, &serde_json::Value::Null, |_| {})
    {
        if tasks.is_empty() {
            return Err("empty array".into());
        }
        serde_json::Value::Array(tasks.into_iter().map(serde_json::Value::String).collect())
    } else {
        return Err("no fenced array".into());
    };
    let serde_json::Value::Array(ref arr) = parsed else {
        return Err("not an array".into());
    };
    validate_string_array(arr, limit).map(|tasks| (tasks, JsonRecovery::Recovered))
}

fn validate_string_array(arr: &[serde_json::Value], limit: usize) -> Result<Vec<String>, String> {
    if arr.is_empty() {
        return Err("empty array".into());
    }
    let count = arr.len().min(limit);
    let mut result = Vec::with_capacity(count);
    for item in arr.iter().take(count) {
        match item {
            serde_json::Value::String(s) => result.push(s.clone()),
            _ => return Err("not a string array".into()),
        }
    }
    Ok(result)
}

/// First ```...``` span inner text, if any.
fn extract_fenced_span(text: &str) -> Option<String> {
    let start = text.find("```")?;
    let rest = &text[start + 3..];
    let rest = rest.strip_prefix("json").unwrap_or(rest);
    let end = rest.find("```")?;
    Some(rest[..end].trim().to_string())
}

#[cfg(test)]
#[path = "../tests/decomposer.rs"]
mod tests;
