use super::*;

fn entry(stack: &str, ndcg: f64, p95: f64) -> LeaderboardEntry {
    LeaderboardEntry {
        stack: stack.to_string(),
        lane: "hermetic".to_string(),
        corpus: "monorepo".to_string(),
        ndcg_at_10: ndcg,
        warm_p95_ms: p95,
        tokens_per_response: 1500.0,
        sync_ms: 100.0,
        bytes_per_loc: 0.5,
        gates_pass: true,
    }
}

#[test]
fn dominated_entry_leaves_frontier() {
    let front = pareto_frontier(&[entry("a", 0.9, 10.0), entry("b", 0.5, 50.0)]);
    assert_eq!(front.len(), 1);
    assert_eq!(front[0].stack, "a");
}

#[test]
fn tradeoff_entries_both_survive() {
    let front = pareto_frontier(&[entry("accurate", 0.9, 90.0), entry("fast", 0.7, 5.0)]);
    assert_eq!(front.len(), 2);
}

#[test]
fn failing_gates_never_rank() {
    let mut bad = entry("bad", 1.0, 1.0);
    bad.gates_pass = false;
    assert!(pareto_frontier(&[bad]).is_empty());
}

#[test]
fn render_lists_both_lanes() {
    let md = render_leaderboard(&[entry("a", 0.8, 10.0)]);
    assert!(md.contains("hermetic"));
    assert!(md.contains("live"));
    assert!(md.contains("(no runs yet)"));
}
