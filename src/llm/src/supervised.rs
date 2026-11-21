//! Supervised bounded execution for match/plan batches.
//!
//! Sync pipeline stages stay pure; async fan-out runs under `Scope` or
//! `SupervisedBatch` with `StreamAbort`-aware `submit_with_abort`. The
//! breaker short-circuits to fallback; `ShadowBridge` observes via the
//! `Runtime` seam and shared `Queue`. No ambient spawn.

use crate::match_::{MatchCandidate, MatchHit, MatchQuery, MatchThresholds};
use crate::purpose::PurposeGate;

/// Sync pipeline under caller-owned supervision (see tests for the
/// `Scope`/`SupervisedBatch` + abort wiring; this stays sync so the
/// supervisor owns retry/backoff/timeout, never `execute`).
pub fn supervised_pipeline(
    query: &MatchQuery,
    candidates: &[MatchCandidate],
    gate: &PurposeGate,
    thresholds: MatchThresholds,
) -> Vec<MatchHit> {
    crate::match_::pipeline(query, candidates, gate, thresholds)
}

#[cfg(test)]
#[path = "../tests/supervised_match.rs"]
mod tests;
