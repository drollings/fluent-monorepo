//! Durable miss log: queries the covered index could not answer.
//! Append-only JSONL beside the other derived manifests; feeds the eval
//! corpora and the calibration watch lists. Best-effort telemetry, never
//! a read path: writers ignore errors, readers treat a missing or
//! corrupt log as empty. Capped so an unattended agent cannot grow it
//! without bound.

use std::path::Path;

/// Miss log filename inside the guidance dir.
pub const MISSES_FILE: &str = "misses.jsonl";

/// Rows kept per log file; older rows drop on the amortized rewrite.
pub const MISS_CAP: usize = 500;

/// One unanswered query.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MissRecord {
    /// Raw query text, truncated to a sane bound at write time.
    pub query: String,
    /// Intent label (`Debug` of the routing intent).
    pub intent: String,
    /// Wall time (ms epoch).
    pub at_ms: i64,
}

/// Query text bound: the log diagnoses retrieval, never archives input.
pub const MAX_QUERY_CHARS: usize = 500;

/// Log path inside the guidance dir.
#[must_use]
pub fn misses_path(guidance_dir: &Path) -> std::path::PathBuf {
    guidance_dir.join(MISSES_FILE)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as i64)
}

/// Whether miss logging is enabled: `GUIDANCE_NO_MISSES=1` opts out.
/// Default on; telemetry must never surprise.
#[must_use]
pub fn misses_enabled() -> bool {
    !std::env::var("GUIDANCE_NO_MISSES").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

/// Append one miss, pruning to [`MISS_CAP`] rows. Never throws for
/// filesystem reasons (telemetry must not fail a read); the binary
/// surfaces nothing on error.
pub fn record_miss(guidance_dir: &Path, query: &str, intent: &str) {
    if !misses_enabled() {
        return;
    }
    let query: String = query.chars().take(MAX_QUERY_CHARS).collect();
    if let Ok(text) = std::fs::read_to_string(misses_path(guidance_dir)) {
        if let Some(last) = text.lines().last() {
            if let Ok(prev) = serde_json::from_str::<MissRecord>(last.trim()) {
                if prev.query == query && prev.intent == intent {
                    return;
                }
            }
        }
    }
    let record = MissRecord {
        query,
        intent: intent.to_string(),
        at_ms: now_ms(),
    };
    if std::fs::create_dir_all(guidance_dir).is_err() {
        return;
    }
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(misses_path(guidance_dir))
    else {
        return;
    };
    use std::io::Write as _;
    let Ok(line) = serde_json::to_string(&record) else {
        return;
    };
    if writeln!(file, "{line}").is_err() {
        return;
    }
    drop(file);
    prune_misses(guidance_dir);
}

/// Read all parseable miss rows; missing or corrupt logs read as empty.
#[must_use]
pub fn read_misses(guidance_dir: &Path) -> Vec<MissRecord> {
    let Ok(text) = std::fs::read_to_string(misses_path(guidance_dir)) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| serde_json::from_str(line.trim()).ok())
        .collect()
}

/// Distinct miss queries as eval-corpus candidates, first-seen order.
/// Human-reviewed before promotion, never auto-promoted: this lists,
/// it never writes corpora. `exclude` drops held-out eval questions
/// (exact match) so the eval loop cannot feed on itself.
#[must_use]
pub fn miss_candidates(guidance_dir: &Path, exclude: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for record in read_misses(guidance_dir) {
        if record.query.trim().is_empty()
            || exclude.iter().any(|known| known == &record.query)
            || out.contains(&record.query)
        {
            continue;
        }
        out.push(record.query);
    }
    out
}

fn prune_misses(guidance_dir: &Path) {
    let path = misses_path(guidance_dir);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= MISS_CAP + 100 {
        return;
    }
    let keep = lines[lines.len() - MISS_CAP..].join("\n") + "\n";
    let tmp = path.with_extension("jsonl.tmp");
    if std::fs::write(&tmp, keep).is_err() {
        return;
    }
    let _ = std::fs::rename(&tmp, &path);
}

#[cfg(test)]
#[path = "../tests/misses.rs"]
mod tests;
