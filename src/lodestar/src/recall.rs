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
    /// Doc-confined FTS (ablation flag only, never shipped `Full`
    /// until calibration promotes it).
    Doc,
    /// Cosine over stored vectors.
    Vector,
    /// Verbs path (symbol lookup or callers), served without fusion.
    Verbs,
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
    /// Verbs route (exact symbol or caller lookup, never fused).
    Verbs,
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

/// Ablation switchboard: which rungs run, how the phrase rung
/// tokenizes, whether the first non-empty rung suppresses the rest.
/// `Full` is the shipped ladder byte-for-byte; the rest is
/// measurement harness, never serving.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecallConfig {
    /// Shipped ladder: precise → phrase (lemma) → vector,
    /// first non-empty rung wins.
    Full,
    /// Precise rung only.
    PreciseOnly,
    /// Phrase rung only, lemma-expanded.
    PhraseOnly,
    /// Precise + phrase with suppression, phrase rung on surface
    /// forms only. The index is untouched in every run, so this
    /// isolates query-side expansion.
    LemmaOff,
    /// Precise → phrase → doc-confined, first non-empty wins. Ablation
    /// flag only: measures doc lift without starving exact answers
    /// (doc fires only on phrase-dry). Never shipped until M8-cal.
    WithDoc,
    /// Every rung runs and all posted routes fuse once — no
    /// suppression. The attempted trail names what the ladder
    /// would have skipped.
    FuseAll,
}

impl RecallConfig {
    /// Rungs this config runs, in ladder order.
    fn rungs(self) -> Vec<Rung> {
        match self {
            RecallConfig::Full | RecallConfig::LemmaOff | RecallConfig::FuseAll => {
                vec![Rung::Precise, Rung::Phrase]
            }
            RecallConfig::WithDoc => vec![Rung::Precise, Rung::Phrase, Rung::Doc],
            RecallConfig::PreciseOnly => vec![Rung::Precise],
            RecallConfig::PhraseOnly => vec![Rung::Phrase],
        }
    }

    /// Whether the vector rung joins when a query vector exists.
    /// Lemma-off excludes it: cosine needs no query terms, so a
    /// vector vote would confound the surface-only comparison.
    /// WithDoc excludes it: doc-lift measurement isolates recall,
    /// never vector backing.
    fn uses_vector(self) -> bool {
        matches!(self, RecallConfig::Full | RecallConfig::FuseAll)
    }

    /// Whether the first non-empty rung wins (ladder) or every rung
    /// runs and fuses (audit).
    fn suppresses(self) -> bool {
        !matches!(self, RecallConfig::FuseAll)
    }

    /// Whether the phrase rung expands through the lemma engine.
    fn lemma_phrase(self) -> bool {
        !matches!(self, RecallConfig::LemmaOff)
    }
}

/// One ladder rung: the tag plus its route closure. First
/// non-empty result wins; later rungs never run.
type RungRoute<'a> = (
    Rung,
    Box<dyn Fn() -> Result<Option<RouteHits>, RecallError> + 'a>,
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

/// Edge-overlap accounting: what the promoter measured. Travels
/// with the gated outcome like the gate report — producer-adjacent
/// signal, reported alongside, never trusted as quality (no
/// threshold reads it).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OverlapReport {
    /// Hits examined for edge overlap.
    pub examined: usize,
    /// Hits sharing at least one atom with their verified edges.
    pub promoted: usize,
}

/// Reorder hits by verified-edge overlap with the query: for each
/// kept fragment, the shared atoms between the expanded query terms
/// and its verified edge names (outgoing callees plus incoming
/// callers from the calls table — never denormalized name text, so
/// the M33 OR-flood cannot recur here). Stable sort, overlap
/// descending: every other order keeps. Never drops, never gates:
/// suppression stays the gate's alone, and an empty stays empty.
pub fn promote_edge_overlap(
    conn: &rusqlite::Connection,
    query: &str,
    hits: Vec<RecallHit>,
) -> Result<(Vec<RecallHit>, OverlapReport), RecallError> {
    let report = OverlapReport {
        examined: hits.len(),
        promoted: 0,
    };
    if hits.is_empty() {
        return Ok((hits, report));
    }
    let terms = super::lemma::expanded_terms(query);
    let ids: serde_json::Value =
        serde_json::json!(hits.iter().map(|hit| hit.id.clone()).collect::<Vec<_>>());
    let mut id_rows = conn
        .prepare(
            "SELECT id, file_path, symbol_name FROM fragments
              WHERE id IN (SELECT value FROM json_each(?1))",
        )
        .map_err(super::index::IndexError::from)?;
    let id_name: std::collections::HashMap<String, (String, String)> = id_rows
        .query_map([ids.to_string()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                (row.get::<_, String>(1)?, row.get::<_, String>(2)?),
            ))
        })
        .map_err(super::index::IndexError::from)?
        .collect::<Result<_, _>>()
        .map_err(super::index::IndexError::from)?;
    let mut outgoing: std::collections::HashMap<(String, String), Vec<String>> =
        std::collections::HashMap::new();
    {
        let pairs: Vec<serde_json::Value> = id_name
            .values()
            .map(|(path, name)| serde_json::json!([path, name]))
            .collect();
        let mut statement = conn
            .prepare(
                "SELECT file_path, caller_symbol, callee FROM calls
                  WHERE (file_path, caller_symbol) IN (SELECT value ->> 0, value ->> 1 FROM json_each(?1))",
            )
            .map_err(super::index::IndexError::from)?;
        let rows = statement
            .query_map([serde_json::json!(pairs).to_string()], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(super::index::IndexError::from)?;
        for row in rows {
            let (path, caller, callee): (String, Option<String>, String) =
                row.map_err(super::index::IndexError::from)?;
            if let Some(caller) = caller {
                outgoing.entry((path, caller)).or_default().push(callee);
            }
        }
    }
    let mut incoming: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    {
        let names: serde_json::Value = serde_json::json!(id_name
            .values()
            .map(|(_, name)| name)
            .collect::<std::collections::BTreeSet<_>>(
        ));
        let mut statement = conn
            .prepare(
                "SELECT callee, caller_symbol FROM calls
                  WHERE callee IN (SELECT value FROM json_each(?1))
                    AND caller_symbol IS NOT NULL",
            )
            .map_err(super::index::IndexError::from)?;
        let rows = statement
            .query_map([names.to_string()], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(super::index::IndexError::from)?;
        for row in rows {
            let (callee, caller): (String, String) = row.map_err(super::index::IndexError::from)?;
            incoming.entry(callee).or_default().push(caller);
        }
    }
    let mut scored: Vec<(usize, RecallHit)> = hits
        .into_iter()
        .map(|hit| {
            let mut edges = Vec::new();
            if let Some((path, name)) = id_name.get(&hit.id) {
                if let Some(callees) = outgoing.get(&(path.clone(), name.clone())) {
                    edges.extend(callees.iter().cloned());
                }
                if let Some(callers) = incoming.get(name) {
                    edges.extend(callers.iter().cloned());
                }
            }
            let overlap = super::gate::grounded_atoms("", &edges.join(" "), "", &terms).len();
            (overlap, hit)
        })
        .collect();
    let promoted = scored.iter().filter(|(overlap, _)| *overlap > 0).count();
    scored.sort_by_key(|item| std::cmp::Reverse(item.0));
    let mut hits: Vec<RecallHit> = scored.into_iter().map(|(_, hit)| hit).collect();
    for (index, hit) in hits.iter_mut().enumerate() {
        hit.rank = index + 1;
    }
    Ok((
        hits,
        OverlapReport {
            examined: report.examined,
            promoted,
        },
    ))
}

/// Run the shipped ladder: precise, then phrase, then vector (only
/// with a query vector). First non-empty rung wins; later rungs
/// never run. Empty queries abstain everywhere.
pub fn recall(
    conn: &rusqlite::Connection,
    staged: &super::vectors::Memtable,
    query: &str,
    query_vector: Option<&[f32]>,
    limit: usize,
) -> Result<RecallOutput, RecallError> {
    recall_with(conn, staged, query, query_vector, limit, RecallConfig::Full)
}

/// The configured ladder: rung subset, phrase tokenization, and the
/// suppression switch come from `config`. `Full` is `recall()`
/// byte-for-byte; every other variant is measurement harness. The
/// attempted trail always names what ran, so suppression (never ran)
/// stays distinguishable from abstention (ran dry).
pub fn recall_with(
    conn: &rusqlite::Connection,
    staged: &super::vectors::Memtable,
    query: &str,
    query_vector: Option<&[f32]>,
    limit: usize,
    config: RecallConfig,
) -> Result<RecallOutput, RecallError> {
    if query.trim().is_empty() {
        return Ok(RecallOutput {
            rung: None,
            attempted: Vec::new(),
            hits: Vec::new(),
        });
    }
    let surface_only = !config.lemma_phrase();
    let mut rungs: Vec<RungRoute<'_>> = Vec::new();
    if config.rungs().contains(&Rung::Precise) {
        rungs.push((
            Rung::Precise,
            Box::new(|| {
                let symbols = super::verbs::symbol(conn, query.trim())?;
                if symbols.is_empty() {
                    return Ok(None);
                }
                Ok(Some(RouteHits {
                    route: Route::Precise,
                    ids: symbols.into_iter().map(|hit| hit.id).collect(),
                }))
            }),
        ));
    }
    if config.rungs().contains(&Rung::Phrase) {
        rungs.push((
            Rung::Phrase,
            Box::new(|| {
                // Both sides share the lemma normalizer: the index
                // carries appended lemma tokens, the query expands the
                // same way — grouped AND, flat OR fallback. The
                // surface-only ablation keeps this structure and drops
                // only the engine variants.
                let groups = if surface_only {
                    super::lemma::surface_groups(query)
                } else {
                    super::lemma::lemma_groups(query)
                };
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
                Ok(Some(RouteHits {
                    route: Route::Lexical,
                    ids: hits.into_iter().map(|hit| hit.id).collect(),
                }))
            }),
        ));
    }
    // Doc-confined rung: same expansion, doc column only, fires only
    // on phrase-dry via ladder suppression. Exact answers never starve
    // behind prose by construction — order, not thresholds, guards it.
    if config.rungs().contains(&Rung::Doc) {
        rungs.push((
            Rung::Doc,
            Box::new(|| {
                let groups = if surface_only {
                    super::lemma::surface_groups(query)
                } else {
                    super::lemma::lemma_groups(query)
                };
                let cjk = common_core::string::cjk_bigrams(query);
                let hits = super::index::search_expanded_doc(
                    conn,
                    &groups,
                    &cjk,
                    limit,
                    &super::index::SearchFilter::all(),
                )?;
                if hits.is_empty() {
                    return Ok(None);
                }
                Ok(Some(RouteHits {
                    route: Route::Lexical,
                    ids: hits.into_iter().map(|hit| hit.id).collect(),
                }))
            }),
        ));
    }
    // The vector rung declines without running when no query vector
    // is provided — declined is not attempted, and the ablation
    // configs that exclude vectors never add it: cosine needs no
    // query terms, so a vector vote would confound those comparisons.
    if query_vector.is_some() && config.uses_vector() {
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
                Ok(Some(RouteHits {
                    route: Route::Vector,
                    ids: hits.into_iter().map(|hit| hit.id).collect(),
                }))
            }),
        ));
    }
    let mut attempted = Vec::new();
    let mut first_nonempty: Option<Rung> = None;
    let mut routes: Vec<RouteHits> = Vec::new();
    if config.suppresses() {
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
        if let Some(route) = outcome {
            first_nonempty = attempted.last().copied();
            routes.push(route);
        }
    } else {
        // Audit mode: every rung runs win or lose, one fusion over
        // the union. Errors abort like the ladder — a fault is never
        // a silent empty.
        for (rung, route) in rungs {
            attempted.push(rung);
            if let Some(found) = route()? {
                if first_nonempty.is_none() {
                    first_nonempty = Some(rung);
                }
                routes.push(found);
            }
        }
    }
    let mut hits = fuse(&routes, RRF_K);
    hits.truncate(limit);
    let rung = if hits.is_empty() {
        None
    } else {
        first_nonempty
    };
    Ok(RecallOutput {
        rung,
        attempted,
        hits,
    })
}
