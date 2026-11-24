//! Leaderboard (§11.2): Pareto frontier plus Markdown rendering. Pure
//! functions over scored entries — no I/O, no ranking on underpowered
//! classes (callers filter by MDE before constructing entries).

/// One scored stack on one corpus/split/lane.
#[derive(Debug, Clone, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct LeaderboardEntry {
    /// Stack name.
    pub stack: String,
    /// Lane (`hermetic` or `live`).
    pub lane: String,
    /// Corpus id.
    pub corpus: String,
    /// Accuracy axis: nDCG@10 (higher is better).
    pub ndcg_at_10: f64,
    /// Latency axis: warm p95 in ms (lower is better).
    pub warm_p95_ms: f64,
    /// Token axis: tokens per response (lower is better).
    pub tokens_per_response: f64,
    /// Freshness axis: incremental sync ms (lower is better).
    pub sync_ms: f64,
    /// Footprint axis: bytes per LOC (lower is better).
    pub bytes_per_loc: f64,
    /// All §4 hard gates passed.
    pub gates_pass: bool,
}

impl LeaderboardEntry {
    /// Five-axis objective vector (maximize accuracy, minimize the rest).
    fn objectives(&self) -> [f64; 5] {
        [
            self.ndcg_at_10,
            -self.warm_p95_ms,
            -self.tokens_per_response,
            -self.sync_ms,
            -self.bytes_per_loc,
        ]
    }
}

/// Pareto frontier: entries no other entry dominates on all five axes
/// with a strict win on at least one. Sorted by nDCG descending.
#[must_use]
pub fn pareto_frontier(entries: &[LeaderboardEntry]) -> Vec<LeaderboardEntry> {
    let mut front: Vec<LeaderboardEntry> = Vec::new();
    for candidate in entries {
        if !candidate.gates_pass {
            continue;
        }
        let dominated = entries.iter().any(|other| {
            other.gates_pass && dominates(&other.objectives(), &candidate.objectives())
        });
        if !dominated {
            front.push(candidate.clone());
        }
    }
    front.sort_by(|a, b| {
        b.ndcg_at_10
            .partial_cmp(&a.ndcg_at_10)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    front
}

fn dominates(a: &[f64; 5], b: &[f64; 5]) -> bool {
    a.iter().zip(b.iter()).all(|(x, y)| x >= y) && a.iter().zip(b.iter()).any(|(x, y)| x > y)
}

/// Render the leaderboard Markdown (`bench/LEADERBOARD.md` body).
#[must_use]
pub fn render_leaderboard(entries: &[LeaderboardEntry]) -> String {
    use std::fmt::Write as _;
    let mut out = String::from("# LEADERBOARD (generated)\n\n");
    for lane in ["hermetic", "live"] {
        let _ = writeln!(out, "## {lane} lane\n");
        out.push_str(
            "| rank | stack | nDCG@10 | warm p95 (ms) | tok/resp | sync (ms) | B/LOC | gates |\n",
        );
        out.push_str("|---|---|---|---|---|---|---|---|\n");
        let mut lane_entries: Vec<&LeaderboardEntry> =
            entries.iter().filter(|e| e.lane == lane).collect();
        lane_entries.sort_by(|a, b| {
            b.ndcg_at_10
                .partial_cmp(&a.ndcg_at_10)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        if lane_entries.is_empty() {
            out.push_str("| — | (no runs yet) | | | | | | |\n");
        }
        for (index, entry) in lane_entries.iter().enumerate() {
            let gates = if entry.gates_pass { "pass" } else { "FAIL" };
            let _ = writeln!(
                out,
                "| {} | {} | {:.4} | {:.1} | {:.0} | {:.0} | {:.3} | {} |",
                index + 1,
                entry.stack,
                entry.ndcg_at_10,
                entry.warm_p95_ms,
                entry.tokens_per_response,
                entry.sync_ms,
                entry.bytes_per_loc,
                gates,
            );
        }
        out.push('\n');
    }
    let front = pareto_frontier(entries);
    out.push_str("## Pareto frontier\n\n");
    if front.is_empty() {
        out.push_str("(empty — no gate-passing entries yet)\n");
    } else {
        for entry in &front {
            let _ = writeln!(
                out,
                "- {} ({}, {:.4})",
                entry.stack, entry.lane, entry.ndcg_at_10
            );
        }
    }
    out
}

#[cfg(test)]
#[path = "../tests/leaderboard.rs"]
mod tests;
