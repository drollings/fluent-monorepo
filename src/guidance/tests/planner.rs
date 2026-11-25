//! Divergence corpus (M2.1): every query where `FsmEngine` and
//! `read::intent` disagree is pinned here with one verdict and its
//! reason. A new disagreement fails loudly instead of silently
//! picking a winner. The tripwire half (one recall-relevant assertion
//! per newly covered divergence) lives beside each row.

use super::QueryPlanner;
use crate::query::strategy::{FsmEngine, QueryIntent};

fn classify_both(query: &str) -> (QueryIntent, QueryIntent) {
    let mut fsm = FsmEngine::new();
    let fsm_intent = fsm.run(query).intent;
    let read_intent = crate::read::intent::classify(query);
    (fsm_intent, read_intent)
}

/// (query, fsm verdict, read verdict, planned verdict, prefer_symbol
/// with flag=false, reason). The fsm/read columns are measured facts
/// about the two classifiers; the planned column is the doctrine
/// verdict; the reason is why. Tune-golden queries never appear here
/// with a planned-vs-fsm split — the confirm set would be the place
/// for behavior-moving cases, and there are none.
const DIVERGENCES: &[(&str, QueryIntent, QueryIntent, QueryIntent, bool, &str)] = &[
    (
        "where is foo defined",
        QueryIntent::HowTo,
        QueryIntent::SingleIdentifier,
        QueryIntent::SingleIdentifier,
        true,
        "exact evidence beats the word ladder: the H-40 NL arm only fires on identifier-shaped subjects, so lowercase subjects fall to HowTo; the read table has no such shape gate",
    ),
    (
        "which crate owns calibration",
        QueryIntent::HowTo,
        QueryIntent::Ownership,
        QueryIntent::Ownership,
        false,
        "Ownership exists only on the read plane; the FSM's how_to_words list claims every what/where question",
    ),
    (
        "who owns this file",
        QueryIntent::CapabilityQuery,
        QueryIntent::Ownership,
        QueryIntent::Ownership,
        false,
        "same read-only intent rule: no query-plane arm names ownership",
    ),
    (
        "major components of this codebase",
        QueryIntent::Conceptual,
        QueryIntent::Orientation,
        QueryIntent::Orientation,
        false,
        "Orientation is the truthful label and exists only on the read plane; the FSM's 5+-word ladder cannot name it",
    ),
    (
        "sync refused",
        QueryIntent::CapabilityQuery,
        QueryIntent::GeneralSearch,
        QueryIntent::CapabilityQuery,
        false,
        "FSM short-phrase arm is more informative than General; neither names a Literal intent (no such variant exists — gap noted, not filled here)",
    ),
    (
        "PRIOR_BOOST swamps RRF error message",
        QueryIntent::Conceptual,
        QueryIntent::GeneralSearch,
        QueryIntent::Conceptual,
        false,
        "mechanical tie (identical plan shape either way); FSM owns ambiguous prose, and Conceptual beats the vacuous General label",
    ),
    (
        "what are the hard gates for the leaderboard",
        QueryIntent::HowTo,
        QueryIntent::Conceptual,
        QueryIntent::HowTo,
        false,
        "mechanical tie; FSM owns ambiguous prose. The how_to_words breadth (what/where triggering HowTo) is a known follow-up, not this milestone",
    ),
];

#[test]
fn divergence_corpus_pins_one_verdict_per_disagreement() {
    for (query, fsm_expected, read_expected, planned, prefer, reason) in DIVERGENCES {
        let (fsm, read) = classify_both(query);
        assert_eq!(
            fsm, *fsm_expected,
            "fsm moved on {query:?} (was: {fsm_expected:?}): re-pin, don't blind-update"
        );
        assert_eq!(
            read, *read_expected,
            "read table moved on {query:?} (was: {read_expected:?}): re-pin, don't blind-update"
        );
        let planned_q = QueryPlanner::plan(query, false);
        assert_eq!(
            planned_q.intent, *planned,
            "verdict drift on {query:?}: {reason}"
        );
        assert_eq!(
            planned_q.prefer_symbol, *prefer,
            "symbol preference drift on {query:?}: {reason}"
        );
    }
}

#[test]
fn agreement_queries_keep_both_verdicts() {
    // The non-divergent battery: planner agrees with both classifiers,
    // and bare identifiers earn symbol preference without any flag.
    let agree = [
        ("fuse_candidates", QueryIntent::SingleIdentifier, true),
        (
            "where is DependencyGraph defined",
            QueryIntent::SingleIdentifier,
            true,
        ),
        (
            "where is apply_scope_prior defined",
            QueryIntent::SingleIdentifier,
            true,
        ),
        ("callers of fuse_candidates", QueryIntent::Graph, false),
        ("callers of render_leaderboard", QueryIntent::Graph, false),
        ("what calls render_leaderboard", QueryIntent::Graph, false),
        (
            "src/guidance/src/query/fusion.rs",
            QueryIntent::FilePath,
            false,
        ),
        ("", QueryIntent::GeneralSearch, false),
        (
            "how does recall gate decide what to drop",
            QueryIntent::HowTo,
            false,
        ),
        (
            "xyzzy-nonexistent-symbol-qqq",
            QueryIntent::SingleIdentifier,
            true,
        ),
        (
            "define render_leaderboard",
            QueryIntent::SingleIdentifier,
            true,
        ),
        (
            "what is a DependencyGraph",
            QueryIntent::SingleIdentifier,
            true,
        ),
    ];
    for (query, intent, prefer) in agree {
        let (fsm, read) = classify_both(query);
        assert_eq!(
            fsm, read,
            "assumed agreement broke on {query:?}: move it to DIVERGENCES"
        );
        let planned = QueryPlanner::plan(query, false);
        assert_eq!(planned.intent, intent, "{query:?}");
        assert_eq!(planned.prefer_symbol, prefer, "{query:?}");
    }
}

#[test]
fn prefer_symbol_flag_only_reasserts_symbol_graph_verdicts() {
    // The flag never hijacks another intent (the H-1/H-52 doctrine);
    // Graph verdicts admit it, everything else ignores it.
    assert!(QueryPlanner::plan("callers of fuse_candidates", true).prefer_symbol);
    assert!(!QueryPlanner::plan("how does recall gate decide what to drop", true).prefer_symbol);
    // Identifiers earn symbol preference without any flag (H-1).
    assert!(QueryPlanner::plan("fuse_candidates", false).prefer_symbol);
    assert!(QueryPlanner::plan("fuse_candidates", true).prefer_symbol);
}
