//! Per-stage counters for the sync → recall → explain pipeline.
//!
//! Collection only: every summary takes references and never
//! mutates served data, so rendering stays byte-identical.

use crate::grounding::GroundingResult;
use crate::query::context_pack::ContextPack;
use crate::read::engine::TraceRow;

/// Recall outcome counts: which rung fired and how many
/// candidates survived each cut. Counts are task-value flow
/// (how much evidence reaches the next stage), never a
/// confidence claim about answer quality.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RecallStats {
    /// Fired rung (`precise`/`phrase`/`vector`/`single`), `None`
    /// on abstention.
    pub rung: Option<String>,
    /// Post-gate candidates at the winning rung.
    pub candidates: usize,
    /// Candidates removed by the rung gate.
    pub gated: usize,
    /// Hits served after limit and force-track.
    pub kept: usize,
    /// Shadow ANN scores for a lexically-tied exact-name group:
    /// `(entity id, vector score)` in served order. Empty when no
    /// tie fired, no embedder was present, or the vector probe
    /// failed — logging only, never a reorder input.
    pub tie_break: Vec<(String, f64)>,
}

impl RecallStats {
    /// Empty stats for an abstained recall (no rung fired).
    #[must_use]
    pub fn abstained() -> Self {
        Self::default()
    }

    /// True when at least one hit was served.
    #[must_use]
    pub fn has_hits(&self) -> bool {
        self.kept > 0
    }

    /// Hits served downstream.
    #[must_use]
    pub fn served(&self) -> usize {
        self.kept
    }
}

/// Admission summary over read-plane trace rows: which
/// candidates rendered and which dropped with what reason.
/// Reasons name the cutting stage, never model confidence.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TraceSummary {
    /// Rows with a rendered outcome (`rendered`, `extractive`).
    pub admitted: usize,
    /// `(candidate, outcome)` for every non-rendered row.
    pub dropped: Vec<(String, String)>,
    /// `(plane, admitted, dropped)` in first-seen plane order.
    pub per_plane: Vec<(String, usize, usize)>,
}

impl TraceSummary {
    /// Summarize trace rows without touching them.
    #[must_use]
    pub fn from_rows(rows: &[TraceRow]) -> Self {
        let mut admitted = 0usize;
        let mut dropped = Vec::new();
        let mut planes: Vec<(String, usize, usize)> = Vec::new();
        for row in rows {
            // First-seen plane order: existing slot wins, else push.
            let mut slot = planes.iter_mut().find(|(plane, _, _)| plane == &row.plane);
            if slot.is_none() {
                planes.push((row.plane.clone(), 0, 0));
                slot = planes.last_mut();
            }
            let slot = slot.expect("just pushed");
            if row.outcome == "rendered" || row.outcome == "extractive" {
                admitted += 1;
                slot.1 += 1;
            } else {
                dropped.push((row.candidate.clone(), row.outcome.clone()));
                slot.2 += 1;
            }
        }
        Self {
            admitted,
            dropped,
            per_plane: planes,
        }
    }
}

/// Context-pack counts: kept versus budget-dropped items.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PackStats {
    /// Items that fit the budget.
    pub kept_items: usize,
    /// Items dropped by the budget.
    pub dropped_items: usize,
}

impl PackStats {
    /// Count a pack without touching it.
    #[must_use]
    pub fn from_pack(pack: &ContextPack) -> Self {
        Self {
            kept_items: pack.items.len(),
            dropped_items: pack.dropped,
        }
    }
}

/// Citation verification counts: verified versus unverified
/// citations. The rate measures outcome correctness, not the
/// confidence any producer reported.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CitationStats {
    /// Citations tracing to provided stages.
    pub verified: usize,
    /// Citations matching no provided stage.
    pub unverified: usize,
}

impl CitationStats {
    /// Count a grounding result without touching it.
    #[must_use]
    pub fn from_grounding(result: &GroundingResult) -> Self {
        Self {
            verified: result.verified_citations.len(),
            unverified: result.unverified_citations.len(),
        }
    }

    /// Share of citations verified (0.0 when none cited).
    #[must_use]
    pub fn verified_rate(&self) -> f64 {
        let total = self.verified + self.unverified;
        if total == 0 {
            0.0
        } else {
            self.verified as f64 / total as f64
        }
    }
}

#[cfg(test)]
#[path = "../tests/stage_stats.rs"]
mod tests;
