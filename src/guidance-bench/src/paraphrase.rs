//! Paraphrase battery (§7.4): reword × golden stability scoring.
//!
//! Pure JSON in, JSON out. Paraphrases are scored against their
//! source golden's relevant set and reported per source — never
//! merged into the golden set (goldens are oracles, rewordings are
//! probes). A reword file carries `{"id","source_id","query"}` lines;
//! unknown `source_id`s drop loudly (empty report section), never
//! silently attributed.

use std::collections::HashMap;

/// One rewording of a golden query.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct ParaphraseCase {
    /// Paraphrase id (never a golden id).
    pub id: String,
    /// Golden id whose relevant set scores this reword.
    pub source_id: String,
    /// Reworded query text, run verbatim.
    pub query: String,
}

impl ParaphraseCase {
    /// Parse one JSONL line.
    pub fn parse_line(line: &str) -> Result<Self, String> {
        serde_json::from_str(line).map_err(|e| format!("parse paraphrase: {e}"))
    }
}

/// One scored rewording.
#[derive(Debug, Clone, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct ParaphraseCaseScore {
    /// Paraphrase id.
    pub id: String,
    /// nDCG@10 against the source golden's relevant set.
    pub ndcg_at_10: f64,
}

/// Per-source stability report: the formulation-spread check behind
/// the rel-003 fragility finding. Spread (max − min) is the verdict
/// number: a source whose rewords spread 1.0 → 0.0 is fragile no
/// matter what its golden phrasing scores.
#[derive(Debug, Clone, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct ParaphraseReport {
    /// Source golden id.
    pub source_id: String,
    /// Reword count scored.
    pub n: usize,
    /// Mean nDCG@10 across rewords.
    pub mean_ndcg: f64,
    /// Worst reword.
    pub min_ndcg: f64,
    /// Best reword.
    pub max_ndcg: f64,
    /// max − min.
    pub spread: f64,
    /// Per-reword scores, input order.
    pub cases: Vec<ParaphraseCaseScore>,
}

/// Score paraphrases against their source goldens' relevant sets.
/// Retrieval maps paraphrase id → ranked paths. Unknown sources and
/// missing retrievals score nothing (empty vec / 0.0), never a guess.
#[must_use]
pub fn score_paraphrases<S: ::std::hash::BuildHasher>(
    goldens: &[crate::GoldenQuery],
    paraphrases: &[ParaphraseCase],
    retrieval: &HashMap<String, Vec<String>, S>,
) -> Vec<ParaphraseReport> {
    let mut order: Vec<&str> = Vec::new();
    let mut by_source: HashMap<&str, Vec<&ParaphraseCase>> = HashMap::new();
    for para in paraphrases {
        if goldens.iter().any(|q| q.id == para.source_id) {
            by_source
                .entry(para.source_id.as_str())
                .or_default()
                .push(para);
            if !order.contains(&para.source_id.as_str()) {
                order.push(para.source_id.as_str());
            }
        }
    }
    order
        .into_iter()
        .map(|source_id| {
            let golden = goldens
                .iter()
                .find(|q| q.id == source_id)
                .expect("known source");
            let relevant: Vec<(String, u32)> = golden
                .relevant
                .iter()
                .map(|d| (d.path.clone(), d.grade))
                .collect();
            let cases: Vec<ParaphraseCaseScore> = by_source[source_id]
                .iter()
                .map(|para| {
                    let ranked: &[String] = retrieval.get(&para.id).map_or(&[], Vec::as_slice);
                    ParaphraseCaseScore {
                        id: para.id.clone(),
                        ndcg_at_10: crate::rank_metrics(ranked, &relevant).ndcg_at_10,
                    }
                })
                .collect();
            let (mut min, mut max, mut sum) = (1.0_f64, 0.0_f64, 0.0_f64);
            for case in &cases {
                min = min.min(case.ndcg_at_10);
                max = max.max(case.ndcg_at_10);
                sum += case.ndcg_at_10;
            }
            let n = cases.len();
            // Canonical zero: negative zero would break byte-identical
            // A/A comparison of report files for no good reason.
            let canonical = |x: f64| if x == 0.0 { 0.0 } else { x };
            let (mean, lo, hi, spread) = if n == 0 {
                (0.0, 0.0, 0.0, 0.0)
            } else {
                (
                    canonical(sum / n as f64),
                    canonical(min),
                    canonical(max),
                    canonical(max - min),
                )
            };
            ParaphraseReport {
                source_id: source_id.to_string(),
                n,
                mean_ndcg: mean,
                min_ndcg: lo,
                max_ndcg: hi,
                spread,
                cases,
            }
        })
        .collect()
}

#[cfg(test)]
#[path = "../tests/paraphrase.rs"]
mod tests;
