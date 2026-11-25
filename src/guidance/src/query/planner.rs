//! Unified query planner: one intent classifier over the query
//! plane, replacing the split brain of `FsmEngine` (fused-path intent)
//! and `read::intent` (scope-gate intent) with a single verdict both
//! shells derive from. Translators (`hybrid::plan_from_query`,
//! `code_plan`, the MCP plan builder) keep the single `SearchPlan`
//! shape; only this module decides intent and symbol preference.

use super::strategy::{FsmEngine, QueryIntent};

/// What the planner decided, before translation to a `SearchPlan`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedQuery {
    /// Unified intent verdict.
    pub intent: QueryIntent,
    /// Symbol-route preference derived from the verdict (plus the
    /// caller's flag where the verdict admits one), never from the
    /// caller alone.
    pub prefer_symbol: bool,
}

/// Single home for intent classification. Pure: no I/O, no model.
pub struct QueryPlanner;

impl QueryPlanner {
    /// Plan one query: unify the two classifiers, then derive symbol
    /// preference from the verdict. Exact evidence (empty, file path,
    /// single identifier) decides first — the `read::intent` rule;
    /// ambiguous queries fall through to the `FsmEngine` arms, whose
    /// verdicts stand unless the divergence corpus pins otherwise.
    /// `prefer_symbol_flag` (the CLI/MCP flag) only re-asserts what a
    /// Symbol/Graph verdict already earns; it can never hijack another
    /// intent.
    #[must_use]
    pub fn plan(query: &str, prefer_symbol_flag: bool) -> PlannedQuery {
        let mut fsm = FsmEngine::new();
        let fsm_intent = fsm.run(query).intent;
        let read_intent = crate::read::intent::classify(query);
        let intent = Self::reconcile(fsm_intent, read_intent);
        let scoped = matches!(intent, QueryIntent::SingleIdentifier | QueryIntent::Graph);
        PlannedQuery {
            prefer_symbol: intent == QueryIntent::SingleIdentifier
                || (prefer_symbol_flag && scoped),
            intent,
        }
    }

    /// Reconcile the two classifiers. Exact-evidence verdicts
    /// (SingleIdentifier, FilePath, empty GeneralSearch) come from the
    /// read-plane table, which was built for exactly those arms; the
    /// FSM owns the rest. Every persistent disagreement is pinned in
    /// the divergence corpus test with its verdict and reason.
    fn reconcile(fsm: QueryIntent, read: QueryIntent) -> QueryIntent {
        use QueryIntent::{CapabilityQuery, Conceptual, HowTo, MultiKeyword};
        if fsm == read {
            return fsm;
        }
        match (&fsm, &read) {
            // Exact evidence wins over word-count ladders: a bare
            // identifier is a definition lookup no matter its length
            // class, a path-shaped query is a file lookup, graph cues
            // belong to the read-plane table (the legacy ladder never
            // emits Graph), and Ownership/Orientation/Provenance exist
            // only on the read plane.
            (
                _,
                QueryIntent::SingleIdentifier
                | QueryIntent::FilePath
                | QueryIntent::Graph
                | QueryIntent::Ownership
                | QueryIntent::Orientation
                | QueryIntent::Provenance,
            ) => read,
            // Ambiguous prose: the FSM arms (HowTo/Conceptual/
            // CapabilityQuery/MultiKeyword) carry the query-shape
            // evidence the read table flattens to General.
            (HowTo | Conceptual | CapabilityQuery | MultiKeyword, _) => fsm,
            // Both non-exact, neither structural: default to the
            // read verdict (stricter table), pinned per case below.
            _ => read,
        }
    }
}

#[cfg(test)]
#[path = "../../tests/planner.rs"]
mod tests;
