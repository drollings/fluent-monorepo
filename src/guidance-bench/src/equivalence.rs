//! Incremental-equivalence checker (§6.1): canonical logical dumps plus
//! probe-rank comparison with an explicit float epsilon. Pure JSON in,
//! verdict out — no index handles cross this boundary.

/// Explicit score epsilon: parallel float accumulation order may move
/// low-order bits, never ranks or magnitudes beyond this.
pub const SCORE_EPSILON: f64 = 1e-5;

/// One probe query's full route ranking: route name to ordered ids.
#[derive(Debug, Clone, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct ProbeRanking {
    /// Probe query id.
    pub query_id: String,
    /// Route name (e.g. `fts`, `vector`, `trigram`).
    pub route: String,
    /// Ordered result ids, best first.
    pub ranked_ids: Vec<String>,
    /// Parallel score list (same order as `ranked_ids`).
    pub scores: Vec<f64>,
}

/// Verdict of one equivalence comparison.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct EquivalenceReport {
    /// True when dumps and probe ranks all match.
    pub equivalent: bool,
    /// Human-readable divergences (empty when equivalent).
    pub divergences: Vec<String>,
}

/// Compare two canonical logical dumps (already keyed by
/// `(kb_id, stable_key, content_hash)`): byte-equality per key.
#[must_use]
pub fn check_dump_equivalence(
    incremental: &serde_json::Value,
    clean: &serde_json::Value,
) -> EquivalenceReport {
    let mut divergences = Vec::new();
    match (incremental.as_object(), clean.as_object()) {
        (Some(incr_map), Some(clean_map)) => {
            for (key, incr_val) in incr_map {
                match clean_map.get(key) {
                    None => divergences.push(format!("missing in clean: {key}")),
                    Some(clean_val) if clean_val != incr_val => {
                        divergences.push(format!("content drift: {key}"));
                    }
                    _ => {}
                }
            }
            for key in clean_map.keys() {
                if !incr_map.contains_key(key) {
                    divergences.push(format!("missing in incremental: {key}"));
                }
            }
        }
        _ => {
            if incremental != clean {
                divergences.push("dump shape mismatch".to_string());
            }
        }
    }
    EquivalenceReport {
        equivalent: divergences.is_empty(),
        divergences,
    }
}

/// Compare probe rankings: exact rank order per route, scores within
/// [`SCORE_EPSILON`]. Deterministic routes must match exactly; ANN
/// routes are compared on stored vectors elsewhere (ALT-1) and enter
/// here only via their recall-floor metric, never as rank equality.
#[must_use]
pub fn check_probe_equivalence(
    incremental: &[ProbeRanking],
    clean: &[ProbeRanking],
) -> EquivalenceReport {
    let mut divergences = Vec::new();
    if incremental.len() != clean.len() {
        divergences.push(format!(
            "probe count {} != {}",
            incremental.len(),
            clean.len()
        ));
        return EquivalenceReport {
            equivalent: false,
            divergences,
        };
    }
    for (incr_probe, clean_probe) in incremental.iter().zip(clean.iter()) {
        if incr_probe.query_id != clean_probe.query_id || incr_probe.route != clean_probe.route {
            divergences.push(format!(
                "probe identity drift: {}/{} vs {}/{}",
                incr_probe.query_id, incr_probe.route, clean_probe.query_id, clean_probe.route
            ));
            continue;
        }
        if incr_probe.ranked_ids != clean_probe.ranked_ids {
            divergences.push(format!(
                "rank order drift: {}/{}",
                incr_probe.query_id, incr_probe.route
            ));
            continue;
        }
        for (index, (incr_score, clean_score)) in incr_probe
            .scores
            .iter()
            .zip(clean_probe.scores.iter())
            .enumerate()
        {
            if (incr_score - clean_score).abs() > SCORE_EPSILON {
                divergences.push(format!(
                    "score drift beyond {SCORE_EPSILON}: {}/{} rank {}",
                    incr_probe.query_id,
                    incr_probe.route,
                    index + 1
                ));
                break;
            }
        }
    }
    EquivalenceReport {
        equivalent: divergences.is_empty(),
        divergences,
    }
}

/// Full equivalence verdict: dump AND probes must both hold.
#[must_use]
pub fn check_equivalence(
    incremental_dump: &serde_json::Value,
    clean_dump: &serde_json::Value,
    incremental_probes: &[ProbeRanking],
    clean_probes: &[ProbeRanking],
) -> EquivalenceReport {
    let dump = check_dump_equivalence(incremental_dump, clean_dump);
    let probes = check_probe_equivalence(incremental_probes, clean_probes);
    let mut divergences = dump.divergences;
    divergences.extend(probes.divergences);
    EquivalenceReport {
        equivalent: divergences.is_empty(),
        divergences,
    }
}

#[cfg(test)]
#[path = "../tests/equivalence.rs"]
mod tests;
