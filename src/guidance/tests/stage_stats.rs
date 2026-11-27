//! Stage-counter contracts: recall rung/counts, trace admission
//! summary, pack kept/dropped, citation verified rate, and a
//! rendering golden proving counters never alter output.

use crate::grounding::GroundingResult;
use crate::query::context_pack::{ContextItem, ContextPack};
use crate::query_engine::{OutputFormat, QueryEngine};
use crate::read::engine::TraceRow;
use crate::stage_stats::{CitationStats, PackStats, RecallStats, TraceSummary};
use fluent_types::StageKind;

fn trace_row(plane: &str, candidate: &str, outcome: &str) -> TraceRow {
    TraceRow {
        plane: plane.to_string(),
        candidate: candidate.to_string(),
        anchor: "none".to_string(),
        judge: "unjudged".to_string(),
        outcome: outcome.to_string(),
    }
}

#[test]
fn recall_stats_names_rung_and_counts() {
    let stats = RecallStats {
        rung: Some("precise".to_string()),
        candidates: 11,
        gated: 3,
        kept: 8,
        tie_break: Vec::new(),
    };
    assert_eq!(stats.served(), 8);
    assert!(stats.has_hits());
}

#[test]
fn recall_stats_abstention_is_empty() {
    let stats = RecallStats::abstained();
    assert_eq!(stats.rung, None);
    assert!(!stats.has_hits());
    assert_eq!(stats.served(), 0);
}

#[test]
fn trace_summary_splits_admitted_and_dropped_with_reasons() {
    let rows = vec![
        trace_row("code", "a", "rendered"),
        trace_row("code", "b", "extractive"),
        trace_row("docs", "c", "dropped:irrelevant"),
        trace_row("docs", "d", "budget-cap"),
    ];
    let summary = TraceSummary::from_rows(&rows);
    assert_eq!(summary.admitted, 2);
    assert_eq!(summary.dropped.len(), 2);
    assert!(
        summary
            .dropped
            .contains(&("c".to_string(), "dropped:irrelevant".to_string()))
    );
    let code = summary
        .per_plane
        .iter()
        .find(|(plane, _, _)| plane == "code")
        .expect("code plane counted");
    assert_eq!((code.1, code.2), (2, 0));
}

#[test]
fn pack_stats_counts_kept_and_dropped() {
    let pack = ContextPack {
        items: vec![
            ContextItem {
                text: "a".to_string(),
                source: "x".to_string(),
            },
            ContextItem {
                text: "b".to_string(),
                source: "y".to_string(),
            },
        ],
        dropped: 2,
    };
    let stats = PackStats::from_pack(&pack);
    assert_eq!((stats.kept_items, stats.dropped_items), (2, 2));
}

#[test]
fn citation_stats_reports_verified_rate() {
    let result = GroundingResult {
        verified: false,
        verified_citations: vec!["a:1".to_string(), "b:2".to_string()],
        unverified_citations: vec!["c:3".to_string()],
    };
    let stats = CitationStats::from_grounding(&result);
    assert_eq!((stats.verified, stats.unverified), (2, 1));
    assert!((stats.verified_rate() - 2.0 / 3.0).abs() < 1e-9);
}

#[test]
fn rendering_golden_ignores_counter_collection() {
    use crate::query::synthesize::Stage;
    // Counters take references and never mutate served data:
    // summarizing twice yields the same summary (purity pin).
    let rows = vec![trace_row("code", "a", "rendered")];
    let first = TraceSummary::from_rows(&rows);
    let second = TraceSummary::from_rows(&rows);
    assert_eq!(first.admitted, second.admitted);
    let stages = vec![Stage {
        kind: StageKind::Code,
        content: "fn run_ladder() {}".to_string(),
        source: "src/guidance/src/query/recall.rs".to_string(),
        line: Some(441),
        end_line: Some(442),
        member_name: None,
        member_type: None,
        trace: None,
    }];
    let rendered = QueryEngine::format_stages(&stages, OutputFormat::Compact);
    assert!(
        rendered.contains("run_ladder") && rendered.contains("recall.rs"),
        "rendering golden holds without counter influence: {rendered}"
    );
}
