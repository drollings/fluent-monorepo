//! Ordered recall ladder with single-kernel fusion: precise, then
//! phrase, then vector — first non-empty rung wins and later rungs
//! never run. Fusion composes the shared RRF kernel over fragment
//! ids (every rung already keys by fragment, so ck's granularity
//! mapping has nothing to do — the day a line-granularity route
//! lands, it maps into fragment spans at the call site, never in a
//! second kernel). Deep vector votes drop beside lexical backing
//! and stay decisive alone.

use std::collections::BTreeMap;

/// RRF damping constant, shared with the measured shape.
pub const RRF_K: f64 = 60.0;
/// Vector rank floor: a vector vote deeper than this drops when its
/// candidate carries lexical backing, and stays decisive without it.
pub const VECTOR_RANK_FLOOR: usize = 50;

/// Which rung fired. Attempted rungs are recorded separately so the
/// audit can tell suppression (never ran) from abstention (ran dry).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum Rung {
    /// Exact symbol match.
    Precise,
    /// Lexical FTS (AND-first, OR fallback).
    Phrase,
    /// Cosine over stored vectors.
    Vector,
}

/// One recall route's ranked id list (rank = position + 1).
#[derive(Debug, Clone)]
pub struct RouteHits {
    /// Route the ids came from.
    pub route: Route,
    /// Fragment ids in served order.
    pub ids: Vec<String>,
}

/// Recall route tag: vector votes floor, lexical votes never do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// Exact symbol route.
    Precise,
    /// Lexical route.
    Lexical,
    /// Vector route.
    Vector,
}

/// One fused hit: fragment id, ordinal score, 1-based rank, and the
/// routes that produced it (the gate narrows vector-only hits).
#[derive(Debug, Clone)]
pub struct RecallHit {
    /// Fragment id.
    pub id: String,
    /// Fused RRF score (ordinal, not a probability).
    pub score: f64,
    /// 1-based fused rank.
    pub rank: usize,
    /// Routes that posted this id, deduplicated in rung order.
    pub routes: Vec<Route>,
}

/// One ladder rung: the tag plus its route closure. First
/// non-empty result wins; later rungs never run.
type RungRoute<'a> = (
    Rung,
    Box<dyn Fn() -> Result<Option<Vec<RecallHit>>, RecallError> + 'a>,
);

/// What the ladder did: firing rung (if any), attempted rungs, hits.
#[derive(Debug, Clone)]
pub struct RecallOutput {
    /// Firing rung, or `None` when every attempted rung ran dry.
    pub rung: Option<Rung>,
    /// Rungs evaluated in order (suppressed rungs never appear).
    pub attempted: Vec<Rung>,
    /// Fused hits in rank order, truncated to the limit.
    pub hits: Vec<RecallHit>,
}

/// Recall failure: index, verb, or vector faults. Unknown queries
/// are empty results, never errors.
#[derive(Debug, thiserror::Error)]
pub enum RecallError {
    /// Index fault.
    #[error("index fault: {0}")]
    Index(#[from] super::index::IndexError),
    /// Verb fault.
    #[error("verb fault: {0}")]
    Verb(#[from] super::verbs::VerbError),
    /// Vector fault.
    #[error("vector fault: {0}")]
    Vector(#[from] super::vectors::VectorError),
}

/// Fuse route id lists through the single kernel: `Σ 1/(K + rank)`
/// per id with canonical posting order (identical multisets sum
/// bitwise identically however the caller collected them). Deep
/// vector votes drop beside lexical backing and stay decisive alone.
/// Order is score descending, fragment id ascending; ranks 1-based.
#[must_use]
pub fn fuse(routes: &[RouteHits], k: f64) -> Vec<RecallHit> {
    let backed: std::collections::HashSet<&str> = routes
        .iter()
        .filter(|route| route.route != Route::Vector)
        .flat_map(|route| route.ids.iter().map(String::as_str))
        .collect();
    let mut postings: Vec<(String, usize)> = Vec::new();
    let mut posted: BTreeMap<String, Vec<Route>> = BTreeMap::new();
    for route in routes {
        for (position, id) in route.ids.iter().enumerate() {
            let rank = position + 1;
            if route.route == Route::Vector
                && rank > VECTOR_RANK_FLOOR
                && backed.contains(id.as_str())
            {
                continue;
            }
            posted.entry(id.clone()).or_default().push(route.route);
            postings.push((id.clone(), rank));
        }
    }
    postings.sort();
    let mut scored: Vec<(f64, String, ())> = search_vector::math::rrf_merge_n(
        postings
            .into_iter()
            .map(|(id, rank)| (id, rank, ()))
            .collect(),
        k,
    );
    scored.sort_by(|left, right| {
        right
            .0
            .partial_cmp(&left.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.1.cmp(&right.1))
    });
    scored
        .into_iter()
        .enumerate()
        .map(|(index, (score, id, ()))| {
            let mut routes: Vec<Route> = posted.remove(&id).unwrap_or_default();
            routes.dedup();
            RecallHit {
                id,
                score,
                rank: index + 1,
                routes,
            }
        })
        .collect()
}

/// Run the ordered ladder: precise, then phrase, then vector (only
/// with a query vector). First non-empty rung wins; later rungs never
/// run. Empty queries abstain everywhere without touching the index.
pub fn recall(
    conn: &rusqlite::Connection,
    staged: &super::vectors::Memtable,
    query: &str,
    query_vector: Option<&[f32]>,
    limit: usize,
) -> Result<RecallOutput, RecallError> {
    if query.trim().is_empty() {
        return Ok(RecallOutput {
            rung: None,
            attempted: Vec::new(),
            hits: Vec::new(),
        });
    }
    let mut rungs: Vec<RungRoute<'_>> = vec![
        (
            Rung::Precise,
            Box::new(|| {
                let symbols = super::verbs::symbol(conn, query.trim())?;
                if symbols.is_empty() {
                    return Ok(None);
                }
                let routes = vec![RouteHits {
                    route: Route::Precise,
                    ids: symbols.into_iter().map(|hit| hit.id).collect(),
                }];
                Ok(Some(fuse(&routes, RRF_K)))
            }),
        ),
        (
            Rung::Phrase,
            Box::new(|| {
                // Both sides share the lemma normalizer: the index
                // carries appended lemma tokens, the query expands the
                // same way — grouped AND, flat OR fallback.
                let groups = super::lemma::lemma_groups(query);
                let cjk = common_core::string::cjk_bigrams(query);
                let hits = super::index::search_expanded(
                    conn,
                    &groups,
                    &cjk,
                    limit,
                    &super::index::SearchFilter::all(),
                )?;
                if hits.is_empty() {
                    return Ok(None);
                }
                let routes = vec![RouteHits {
                    route: Route::Lexical,
                    ids: hits.into_iter().map(|hit| hit.id).collect(),
                }];
                Ok(Some(fuse(&routes, RRF_K)))
            }),
        ),
    ];
    // The vector rung declines without running when no query vector
    // is provided — declined is not attempted, and the audit below
    // proves the suppression.
    if query_vector.is_some() {
        rungs.push((
            Rung::Vector,
            Box::new(|| {
                let Some(vector) = query_vector else {
                    return Ok(None);
                };
                let hits = super::vectors::search_exact(
                    conn,
                    staged,
                    vector,
                    limit,
                    &super::index::SearchFilter::all(),
                )?;
                if hits.is_empty() {
                    return Ok(None);
                }
                let routes = vec![RouteHits {
                    route: Route::Vector,
                    ids: hits.into_iter().map(|hit| hit.id).collect(),
                }];
                Ok(Some(fuse(&routes, RRF_K)))
            }),
        ));
    }
    let mut attempted = Vec::new();
    // The shared ordered-fallback combinator: first non-empty rung
    // wins, later rungs never run, errors abort. The attempted log
    // beside it tells suppression apart from abstention.
    let outcome = fluent_wvr::ladder::first_accept_in_order_sync(
        rungs,
        |(rung, route): RungRoute<'_>| {
            attempted.push(rung);
            route()
        },
        |_: &RecallError| true,
    )?;
    let mut hits = outcome.unwrap_or_default();
    hits.truncate(limit);
    let rung = if hits.is_empty() {
        None
    } else {
        attempted.last().copied()
    };
    Ok(RecallOutput {
        rung,
        attempted,
        hits,
    })
}
