//! Intent-routed recall: caller-seeking serves the verbs callers
//! path, definition-seeking serves symbol lookup, everything else
//! runs the ordered ladder. Steering needs a resolved symbol and a
//! non-empty verbs answer — an unresolvable target falls back to
//! the ladder, never an empty answer.

/// Pre-registered steering floor: every firing rule reports at or
/// above it, unknown reports zero. Below it the ladder serves.
pub const STEER_CONFIDENCE: f64 = 0.7;

/// Where a query was served: a verbs path or the ladder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServedRoute {
    /// Caller files via the verbs callers path.
    VerbsCaller {
        /// Resolved symbol the callers were served for.
        target: String,
    },
    /// Definitions via verbs symbol lookup.
    VerbsSymbol {
        /// Resolved symbol the definitions were served for.
        target: String,
    },
    /// The ordered ladder, steered or fallback.
    Ladder,
}

/// Routed recall: the verdict, where it was served, and the
/// ladder-shaped output the gate and composer already consume.
#[derive(Debug, Clone)]
pub struct RoutedRecall {
    /// Intent verdict the routing decision read.
    pub verdict: super::intent::IntentVerdict,
    /// Path that served this query.
    pub route: ServedRoute,
    /// Fused hits in rank order, truncated to the limit.
    pub output: super::recall::RecallOutput,
}

/// Innermost fragment enclosing one call line: the caller's own
/// definition when the call sits inside a symbol, nothing when the
/// call site falls between symbols. One query per caller, order
/// kept, duplicates dropped — serving follows verb order.
fn enclosing_fragments(
    conn: &rusqlite::Connection,
    callers: &[super::verbs::CallerHit],
    limit: usize,
) -> Result<Vec<String>, super::recall::RecallError> {
    let mut statement = conn
        .prepare(
            "SELECT id FROM fragments
             WHERE file_path = ?1 AND start_line <= ?2 AND end_line >= ?2
             ORDER BY start_line DESC LIMIT 1",
        )
        .map_err(super::index::IndexError::from)?;
    let mut ids = Vec::new();
    for caller in callers {
        let found: Option<String> = match statement
            .query_row(rusqlite::params![caller.caller_file, caller.line], |row| {
                row.get(0)
            }) {
            Ok(id) => Some(id),
            Err(rusqlite::Error::QueryReturnedNoRows) => None,
            Err(error) => return Err(super::index::IndexError::from(error).into()),
        };
        if let Some(id) = found {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        if ids.len() >= limit {
            break;
        }
    }
    Ok(ids)
}

/// Verb hits in served order: ordinal scores (rank reciprocal),
/// verbs-tagged so the gate treats them like exact lexical votes.
fn verb_hits(ids: Vec<String>) -> Vec<super::recall::RecallHit> {
    ids.into_iter()
        .enumerate()
        .map(|(index, id)| super::recall::RecallHit {
            id,
            score: 1.0 / (index as f64 + 1.0),
            rank: index + 1,
            routes: vec![super::recall::Route::Verbs],
        })
        .collect()
}

/// Route with a precomputed verdict: the serving seam that
/// classifies once. `route` classifies inline for single-phase
/// callers; multi-phase pipelines classify for their own ledger
/// and share the verdict here instead of paying the pipeline twice.
pub fn route_with_verdict(
    conn: &rusqlite::Connection,
    staged: &super::vectors::Memtable,
    query: &str,
    verdict: super::intent::IntentVerdict,
    query_vector: Option<&[f32]>,
    limit: usize,
    config: super::recall::RecallConfig,
) -> Result<RoutedRecall, super::recall::RecallError> {
    let ladder = || {
        super::recall::recall_with(conn, staged, query, query_vector, limit, config).map(|output| {
            RoutedRecall {
                verdict: verdict.clone(),
                route: ServedRoute::Ladder,
                output,
            }
        })
    };
    if verdict.confidence < STEER_CONFIDENCE {
        return ladder();
    }
    let target = verdict.target.clone().unwrap_or_default();
    if target.is_empty() {
        return ladder();
    }
    match verdict.intent {
        super::intent::Intent::CallerSeeking => {
            let symbols = super::verbs::symbol(conn, &target)?;
            if symbols.is_empty() {
                return ladder();
            }
            let callers = super::verbs::callers(conn, &target)?;
            if callers.is_empty() {
                // Resolved but uncalled: serve the definition
                // instead of ladder junk — an exact answer about
                // the asked subject beats a fuzzy guess. The gate
                // still filters; starvation still falls back.
                return match definition_hits(symbols, limit) {
                    Some(hits) => Ok(RoutedRecall {
                        verdict,
                        route: ServedRoute::VerbsSymbol { target },
                        output: super::recall::RecallOutput {
                            rung: Some(super::recall::Rung::Verbs),
                            attempted: vec![super::recall::Rung::Verbs],
                            hits,
                        },
                    }),
                    None => ladder(),
                };
            }
            let hits = verb_hits(enclosing_fragments(conn, &callers, limit)?);
            if hits.is_empty() {
                return ladder();
            }
            Ok(RoutedRecall {
                verdict,
                route: ServedRoute::VerbsCaller { target },
                output: super::recall::RecallOutput {
                    rung: Some(super::recall::Rung::Verbs),
                    attempted: vec![super::recall::Rung::Verbs],
                    hits,
                },
            })
        }
        super::intent::Intent::DefinitionSeeking => {
            let symbols = super::verbs::symbol(conn, &target)?;
            match definition_hits(symbols, limit) {
                Some(hits) => Ok(RoutedRecall {
                    verdict,
                    route: ServedRoute::VerbsSymbol { target },
                    output: super::recall::RecallOutput {
                        rung: Some(super::recall::Rung::Verbs),
                        attempted: vec![super::recall::Rung::Verbs],
                        hits,
                    },
                }),
                None => ladder(),
            }
        }
        _ => ladder(),
    }
}

/// Definition ids in served order, `None` when empty: one shape
/// for the definition-seeking arm and the caller fallback below —
/// never two constructions for one answer.
fn definition_hits(
    symbols: Vec<super::verbs::SymbolHit>,
    limit: usize,
) -> Option<Vec<super::recall::RecallHit>> {
    let hits = verb_hits(
        symbols
            .into_iter()
            .map(|symbol| symbol.id)
            .take(limit)
            .collect(),
    );
    if hits.is_empty() {
        None
    } else {
        Some(hits)
    }
}
/// a starved verbs arm replays exactly what the ladder serves, so
/// a new route can lift but never starve. Both arms share the
/// caller's gate (ablations vary it; the fallback does not).
pub fn route_gated(
    conn: &rusqlite::Connection,
    staged: &super::vectors::Memtable,
    query: &str,
    query_vector: Option<&[f32]>,
    limit: usize,
    config: super::recall::RecallConfig,
    gate: &super::gate::RecallGate,
) -> Result<GatedRecall, super::recall::RecallError> {
    let verdict = super::intent::classify(query);
    route_gated_with_verdict(
        conn,
        staged,
        query,
        verdict,
        query_vector,
        limit,
        config,
        gate,
    )
}

/// Gated routing with a precomputed verdict: the serving seam that
/// classifies once. Multi-phase pipelines share their verdict here
/// instead of paying the pipeline twice.
pub fn route_gated_with_verdict(
    conn: &rusqlite::Connection,
    staged: &super::vectors::Memtable,
    query: &str,
    verdict: super::intent::IntentVerdict,
    query_vector: Option<&[f32]>,
    limit: usize,
    config: super::recall::RecallConfig,
    gate: &super::gate::RecallGate,
) -> Result<GatedRecall, super::recall::RecallError> {
    let routed = route_with_verdict(conn, staged, query, verdict, query_vector, limit, config)?;
    let super::recall::RecallOutput {
        rung,
        attempted,
        hits,
    } = routed.output;
    let (kept, report) = super::gate::apply_gate(conn, hits, query, gate).map_err(gate_fault)?;
    // Honest abstention travels with the gate: kept sets naming
    // nothing are served empty. Disabled replays byte-identically.
    let target = routed.verdict.target.clone();
    let (kept, naming) =
        super::gate::apply_naming_abstention(conn, kept, query, target.as_deref(), gate)
            .map_err(gate_fault)?;
    let report = if naming.abstained {
        super::gate::GateReport {
            kept: 0,
            dropped: report.dropped + naming.examined,
        }
    } else {
        report
    };
    if !kept.is_empty() || routed.route == ServedRoute::Ladder {
        let (kept, overlap) = super::recall::promote_edge_overlap(conn, query, kept)?;
        return Ok(GatedRecall {
            routed: RoutedRecall {
                verdict: routed.verdict,
                route: routed.route,
                output: super::recall::RecallOutput {
                    rung,
                    attempted,
                    hits: kept.clone(),
                },
            },
            kept,
            report,
            overlap,
        });
    }
    let ladder = super::recall::recall_with(conn, staged, query, query_vector, limit, config)?;
    let super::recall::RecallOutput {
        rung: ladder_rung,
        attempted: ladder_attempted,
        hits: ladder_hits,
    } = ladder;
    let (kept, report) =
        super::gate::apply_gate(conn, ladder_hits, query, gate).map_err(gate_fault)?;
    let (kept, naming) =
        super::gate::apply_naming_abstention(conn, kept, query, target.as_deref(), gate)
            .map_err(gate_fault)?;
    let report = if naming.abstained {
        super::gate::GateReport {
            kept: 0,
            dropped: report.dropped + naming.examined,
        }
    } else {
        report
    };
    let (kept, overlap) = super::recall::promote_edge_overlap(conn, query, kept)?;
    Ok(GatedRecall {
        routed: RoutedRecall {
            verdict: routed.verdict,
            route: ServedRoute::Ladder,
            output: super::recall::RecallOutput {
                rung: ladder_rung,
                attempted: ladder_attempted,
                hits: kept.clone(),
            },
        },
        kept,
        report,
        overlap,
    })
}

/// Gated outcome: which route served, what the gate kept, and why.
#[derive(Debug, Clone)]
pub struct GatedRecall {
    /// Route that served (post-fallback).
    pub routed: RoutedRecall,
    /// Gate-kept hits in served order.
    pub kept: Vec<super::recall::RecallHit>,
    /// Keep/drop accounting for the served arm.
    pub report: super::gate::GateReport,
    /// Edge-overlap accounting for the served arm.
    pub overlap: super::recall::OverlapReport,
}

/// Gate faults surface as index faults: the gate reads fragments,
/// and only the index can fail it.
fn gate_fault(error: super::gate::GateError) -> super::recall::RecallError {
    match error {
        super::gate::GateError::Index(index) => super::recall::RecallError::Index(index),
    }
}

/// Route one query: classify, then serve verbs when the verdict is
/// confident and resolves, else the ladder. Single-phase callers
/// use this; the explain pipeline shares its verdict instead.
pub fn route(
    conn: &rusqlite::Connection,
    staged: &super::vectors::Memtable,
    query: &str,
    query_vector: Option<&[f32]>,
    limit: usize,
    config: super::recall::RecallConfig,
) -> Result<RoutedRecall, super::recall::RecallError> {
    let verdict = super::intent::classify(query);
    route_with_verdict(conn, staged, query, verdict, query_vector, limit, config)
}
