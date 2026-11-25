//! Scored-run assembly: per-query metrics plus aggregate rollups.
//!
//! Pure JSON in, JSON out. `run_result.json` keeps its aggregate
//! `metrics` object (leaderboard/compare read it unchanged) and gains
//! a per-query `queries` array so `bench diff` can attribute movement
//! without re-running retrieval.

use std::collections::HashMap;

/// Per-query score: the unit `bench diff` reasons about.
#[derive(Debug, Clone, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct QueryScore {
    /// Golden query id.
    pub id: String,
    /// Query class (identifier, literal, ...).
    pub class: String,
    /// Tune (`dev`) or heldout (`test`) split.
    pub split: String,
    /// Graded nDCG@10 (1.0 for empty-relevant controls).
    pub ndcg_at_10: f64,
    /// Mean reciprocal rank of the first relevant hit (0 when none).
    pub mrr: f64,
    /// 1.0 when any relevant path ranks within 1.
    pub recall_at_1: f64,
    /// 1.0 when any relevant path ranks within 5.
    pub recall_at_5: f64,
    /// 1.0 when any relevant path ranks within 10.
    pub recall_at_10: f64,
    /// 1-based rank of the first relevant hit, when any ranked.
    pub first_hit_rank: Option<usize>,
    /// Rank-1 path, when the list is non-empty.
    pub top1: Option<String>,
    /// Abstention signal for must-abstain controls (`control: true`):
    /// `Some(true)` when the ranked list is empty, `Some(false)`
    /// when junk was returned. `None` for non-control queries.
    /// Parallel to the vacuous control nDCG, never a redefinition.
    pub control_abstained: Option<bool>,
}

/// Score every golden against a ranked-path map (`id` → paths).
#[must_use]
pub fn score_queries<S: ::std::hash::BuildHasher>(
    goldens: &[crate::GoldenQuery],
    retrieval: &HashMap<String, Vec<String>, S>,
) -> Vec<QueryScore> {
    goldens
        .iter()
        .map(|query| {
            let ranked: &[String] = retrieval.get(&query.id).map_or(&[], Vec::as_slice);
            let relevant: Vec<(String, u32)> = query
                .relevant
                .iter()
                .map(|d| (d.path.clone(), d.grade))
                .collect();
            let metrics = crate::rank_metrics(ranked, &relevant);
            let first_hit_rank = relevant
                .iter()
                .filter_map(|(path, _)| ranked.iter().position(|hit| hit == path).map(|i| i + 1))
                .min();
            QueryScore {
                id: query.id.clone(),
                class: query.class.clone(),
                split: query.split.clone(),
                ndcg_at_10: metrics.ndcg_at_10,
                mrr: metrics.mrr,
                recall_at_1: metrics.recall_at_1,
                recall_at_5: metrics.recall_at_5,
                recall_at_10: metrics.recall_at_10,
                first_hit_rank,
                top1: ranked.first().cloned(),
                control_abstained: query.control.then_some(ranked.is_empty()),
            }
        })
        .collect()
}

/// Aggregate means over one split (mirrors the `bench run` rollup).
/// `control_abstain_rate` averages over control queries only and is
/// omitted when the split carries none.
#[must_use]
pub fn aggregate_scores(scores: &[QueryScore]) -> HashMap<String, f64> {
    let mut sums: HashMap<String, (f64, usize)> = HashMap::new();
    for score in scores {
        for (key, value) in [
            ("ndcg_at_10", score.ndcg_at_10),
            ("mrr", score.mrr),
            ("recall_at_1", score.recall_at_1),
            ("recall_at_5", score.recall_at_5),
            ("recall_at_10", score.recall_at_10),
        ] {
            let entry = sums.entry(key.to_string()).or_insert((0.0, 0));
            entry.0 += value;
            entry.1 += 1;
        }
        if let Some(abstained) = score.control_abstained {
            let entry = sums
                .entry("control_abstain_rate".to_string())
                .or_insert((0.0, 0));
            entry.0 += f64::from(abstained);
            entry.1 += 1;
        }
    }
    sums.into_iter()
        .map(|(key, (sum, n))| (key, if n == 0 { 0.0 } else { sum / n as f64 }))
        .collect()
}

/// Per-class means over one split: the same rollup as
/// `aggregate_scores` computed per query class, so class regressions
/// cannot hide inside a flat aggregate. Deterministic key order
/// (class sort) for byte-stable output.
#[must_use]
pub fn aggregate_by_class(
    scores: &[QueryScore],
) -> std::collections::BTreeMap<String, std::collections::HashMap<String, f64>> {
    let mut classes: std::collections::BTreeMap<&str, Vec<&QueryScore>> =
        std::collections::BTreeMap::new();
    for score in scores {
        classes.entry(score.class.as_str()).or_default().push(score);
    }
    classes
        .into_iter()
        .map(|(class, group)| {
            let owned: Vec<QueryScore> = group.into_iter().cloned().collect();
            (class.to_string(), aggregate_scores(&owned))
        })
        .collect()
}

/// Render a per-query diff between two scored runs (before → after).
/// Moved queries sort by absolute nDCG delta, largest first; unchanged
/// queries collapse to a count so real movement stays visible.
#[must_use]
pub fn render_diff(before: &[QueryScore], after: &[QueryScore]) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let before_map: HashMap<&str, &QueryScore> =
        before.iter().map(|s| (s.id.as_str(), s)).collect();
    let after_map: HashMap<&str, &QueryScore> = after.iter().map(|s| (s.id.as_str(), s)).collect();
    let mut moved: Vec<(&str, f64, f64)> = Vec::new();
    let mut unchanged = 0usize;
    let mut flips: Vec<(&str, bool, bool)> = Vec::new();
    let mut only_before: Vec<&str> = Vec::new();
    let mut only_after: Vec<&str> = Vec::new();
    for (id, old) in &before_map {
        match after_map.get(id) {
            Some(new) if (old.ndcg_at_10 - new.ndcg_at_10).abs() > 1e-9 => {
                moved.push((*id, old.ndcg_at_10, new.ndcg_at_10));
            }
            Some(_) => unchanged += 1,
            None => only_before.push(id),
        }
        // Abstention flips are nDCG-invisible by design (controls score
        // vacuous 1.0 either way); surface them as their own section so
        // abstain work is measurable in the primary verdict tool.
        if let (Some(old_abstained), Some(new)) = (old.control_abstained, after_map.get(id)) {
            if let Some(new_abstained) = new.control_abstained {
                if old_abstained != new_abstained {
                    flips.push((*id, old_abstained, new_abstained));
                }
            }
        }
    }
    for id in after_map.keys() {
        if !before_map.contains_key(id) {
            only_after.push(*id);
        }
    }
    moved.sort_by(|a, b| {
        (b.1 - b.2)
            .abs()
            .partial_cmp(&(a.1 - a.2).abs())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let _ = writeln!(out, "moved queries: {}", moved.len());
    for (id, old, new) in moved {
        let arrow = if new > old { "▲" } else { "▼" };
        let _ = writeln!(
            out,
            "{arrow} {id}: {old:.4} -> {new:.4} ({:+.4})",
            new - old
        );
    }
    let _ = writeln!(out, "unchanged: {unchanged}");
    if !flips.is_empty() {
        flips.sort_unstable();
        let _ = writeln!(out, "control flips: {}", flips.len());
        for (id, old, new) in flips {
            let _ = writeln!(out, "○ {id}: abstained {old} -> {new}");
        }
    }
    if !only_before.is_empty() {
        let _ = writeln!(out, "only in before: {}", only_before.join(", "));
    }
    if !only_after.is_empty() {
        let _ = writeln!(out, "only in after: {}", only_after.join(", "));
    }
    out
}

#[cfg(test)]
#[path = "../tests/runner.rs"]
mod tests;
