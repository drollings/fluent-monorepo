//! Proxy retrieval metrics (§7.1): recall@k, MRR, graded nDCG — all pure
//! functions over ranked path lists so the harness stays hermetic.

/// Ranked-list metrics for one query at path granularity.
#[derive(Debug, Clone, Copy, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct RankMetrics {
    /// 1.0 when any relevant path ranks within 1.
    pub recall_at_1: f64,
    /// 1.0 when any relevant path ranks within 5.
    pub recall_at_5: f64,
    /// 1.0 when any relevant path ranks within 10.
    pub recall_at_10: f64,
    /// 1.0 when any relevant path ranks within 20.
    pub recall_at_20: f64,
    /// Mean reciprocal rank of the first relevant hit (0 when none).
    pub mrr: f64,
    /// Graded nDCG@10 over primary=2 / secondary=1 labels.
    pub ndcg_at_10: f64,
}

/// Score one ranked path list against graded relevance.
///
/// `ranked` holds workspace-relative paths in rank order; `relevant`
/// pairs each golden path with its grade. Matching is exact on the
/// path string; duplicates in `ranked` keep their first position.
#[must_use]
pub fn rank_metrics(ranked: &[String], relevant: &[(String, u32)]) -> RankMetrics {
    if relevant.is_empty() {
        return RankMetrics {
            recall_at_1: 1.0,
            recall_at_5: 1.0,
            recall_at_10: 1.0,
            recall_at_20: 1.0,
            mrr: 1.0,
            ndcg_at_10: 1.0,
        };
    }
    let first_rank = |path: &str| ranked.iter().position(|hit| hit == path).map(|i| i + 1);
    let best = relevant
        .iter()
        .filter_map(|(path, _)| first_rank(path))
        .min();
    let recall_at = |k: usize| {
        if best.is_some_and(|rank| rank <= k) {
            1.0
        } else {
            0.0
        }
    };
    let mrr = best.map_or(0.0, |rank| 1.0 / rank as f64);
    RankMetrics {
        recall_at_1: recall_at(1),
        recall_at_5: recall_at(5),
        recall_at_10: recall_at(10),
        recall_at_20: recall_at(20),
        mrr,
        ndcg_at_10: ndcg_at_k(ranked, relevant, 10),
    }
}

fn gain(grade: u32) -> f64 {
    f64::from(grade)
}

fn ndcg_at_k(ranked: &[String], relevant: &[(String, u32)], k: usize) -> f64 {
    let grade_of = |path: &str| {
        relevant
            .iter()
            .find(|(p, _)| p == path)
            .map_or(0, |(_, grade)| *grade)
    };
    let dcg: f64 = ranked
        .iter()
        .take(k)
        .enumerate()
        .map(|(i, path)| gain(grade_of(path)) / ((i + 2) as f64).log2())
        .sum();
    let mut grades: Vec<u32> = relevant.iter().map(|(_, grade)| *grade).collect();
    grades.sort_unstable_by(|a, b| b.cmp(a));
    let idcg: f64 = grades
        .into_iter()
        .take(k)
        .enumerate()
        .map(|(i, grade)| gain(grade) / ((i + 2) as f64).log2())
        .sum();
    if idcg == 0.0 {
        1.0
    } else {
        dcg / idcg
    }
}

#[cfg(test)]
#[path = "../tests/metrics.rs"]
mod tests;
