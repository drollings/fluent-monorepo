//! Provenance-tagged contrast rendering: two knowledge sources,
//! one question, juxtaposed answers. Pure layout over caller-built
//! rows — no retrieval, no synthesis, no model. Juxtaposition only:
//! the renderer never writes comparison prose, so it cannot invent
//! a relationship the recall did not establish. An empty side
//! renders an explicit abstention marker, never silence.
use super::lod::lod_text_or_last;

/// One rendered answer row: what to show, at which detail, from
/// where. Tiers follow the LOD contract (`tiers[0]` full text
/// preferred; higher tiers optional compressions); the level picks
/// per the shared tier-selection rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContrastRow {
    /// Row label within its side (symbol name, path, rank — the
    /// caller's vocabulary, never invented here).
    pub label: String,
    /// Detail tiers, fullest first. Empty tiers fall back to the
    /// label through the shared rule.
    pub tiers: Vec<String>,
    /// Node + path provenance: agents always tell sources apart.
    pub provenance: String,
}

impl ContrastRow {
    /// One row with a single full-text tier.
    pub fn new(label: &str, body: &str, provenance: &str) -> Self {
        Self {
            label: label.to_string(),
            tiers: vec![body.to_string()],
            provenance: provenance.to_string(),
        }
    }
}

/// Render two sides side-by-side-as-stacked-blocks: paired by rank
/// position (stated, never an invented alignment), every row
/// provenance-tagged. Deterministic: same rows, same text.
#[must_use]
pub fn render_contrast(
    heading: &str,
    left_name: &str,
    left: &[ContrastRow],
    right_name: &str,
    right: &[ContrastRow],
    level: u8,
) -> String {
    use std::fmt::Write as _;
    let mut out = format!("## Contrast: {heading}\n");
    let _ = writeln!(out, "left: {left_name} | right: {right_name}");
    // At least one pair block, so empty sides abstain explicitly
    // instead of rendering nothing at all.
    let width = left.len().max(right.len()).max(1);
    for index in 0..width {
        let _ = writeln!(out, "\n--- pair {} ---", index + 1);
        match left.get(index) {
            Some(row) => {
                let _ = writeln!(
                    out,
                    "A [{}]: {}\n{}",
                    row.provenance,
                    row.label,
                    lod_text_or_last(&row.tiers, &row.label, level)
                );
            }
            None => {
                out.push_str("A: no counterpart served\n");
            }
        }
        match right.get(index) {
            Some(row) => {
                let _ = writeln!(
                    out,
                    "B [{}]: {}\n{}",
                    row.provenance,
                    row.label,
                    lod_text_or_last(&row.tiers, &row.label, level)
                );
            }
            None => {
                out.push_str("B: no counterpart served\n");
            }
        }
    }
    out
}

#[cfg(test)]
#[path = "../tests/contrast.rs"]
mod tests;
