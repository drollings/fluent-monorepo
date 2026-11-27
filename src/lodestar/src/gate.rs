//! Relevance gate ahead of serving: task-value grounding plus
//! producer self-doubt, measured on separate axes. A hit must name
//! the query subject (how many significant query terms its content
//! mentions) and, when it rides the vector rung alone, must sit near
//! the query's best vector evidence (margin below the best score of
//! the same query, never an absolute cross-corpus floor — absolute
//! floors do not transfer across corpora). Strictness is decided once
//! per serving surface, never per call site.

/// Gate thresholds for one serving. Keep-all default: recall behaves
/// identically until a surface policy promotes measured values.
/// `fail_open` is the abstain doctrine switch: true keeps a set that
/// would otherwise empty; false lets an all-junk set empty so the
/// caller abstains honestly.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RecallGate {
    /// Minimum significant query terms a hit's content must mention.
    /// Zero keeps everything on this axis.
    pub min_matched_terms: usize,
    /// Vector-only hits scoring further than this below the query's
    /// best vector evidence drop. `1.0` or more keeps everything.
    pub vector_margin: f64,
    /// False lets an all-dropped set empty (abstain path).
    pub fail_open: bool,
}

impl Default for RecallGate {
    fn default() -> Self {
        Self {
            min_matched_terms: 0,
            vector_margin: 1.0,
            fail_open: true,
        }
    }
}

impl RecallGate {
    /// True when no hit can drop on either axis.
    #[must_use]
    pub fn is_keep_all(self) -> bool {
        self.min_matched_terms == 0 && self.vector_margin >= 1.0
    }
}

/// Scaled term floor for a query length: half the terms, clamped to
/// `[1, 3]`. Empty queries floor at zero (nothing asked, nothing
/// filtered).
#[must_use]
pub fn scaled_min_terms(query_term_count: usize) -> usize {
    if query_term_count == 0 {
        return 0;
    }
    (query_term_count / 2).clamp(1, 3)
}

/// Serving surface: the single home for strictness. Search and MCP
/// run the term floor strict (junk-only sets empty); vector keeps the
/// floor but fail-open (mixed sets narrow, pure-junk sets stay —
/// semantic hits may name no query terms, and the surface doubles as
/// the raw inspection path). The margin axis stays keep-all on every
/// surface until calibration promotes a measured value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    /// Interactive search.
    Search,
    /// Raw vector inspection.
    Vector,
    /// Agent contract (strict like search).
    Mcp,
}

/// Policy for one surface: floor from the query length, strictness
/// from the surface. One mapping, no per-call-site derivation.
#[must_use]
pub fn policy_for_surface(query_terms: usize, surface: Surface) -> RecallGate {
    let floor = scaled_min_terms(query_terms);
    match surface {
        Surface::Search | Surface::Mcp => RecallGate {
            min_matched_terms: floor,
            vector_margin: 1.0,
            fail_open: false,
        },
        Surface::Vector => RecallGate {
            min_matched_terms: floor,
            vector_margin: 1.0,
            fail_open: true,
        },
    }
}

/// Outcome of one gate pass, for logs and calibration reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GateReport {
    /// Hits kept.
    pub kept: usize,
    /// Hits dropped.
    pub dropped: usize,
}

/// Abstention reason when the ladder found nothing: names the
/// attempted rungs so the refusal stays checkable. Mirrors the
/// serving contract sentence (what was tried), never the scores.
#[must_use]
pub fn no_match_reason(attempted: &[super::recall::Rung]) -> String {
    use super::recall::Rung;
    let mut rungs = Vec::new();
    for rung in attempted {
        rungs.push(match rung {
            Rung::Precise => "precise match",
            Rung::Phrase => "corroborating phrase",
            Rung::Doc => "doc-confined phrase",
            Rung::Vector => "approximate concept",
            Rung::Verbs => "verbs lookup",
        });
    }
    if rungs.is_empty() {
        return "nothing asked".to_string();
    }
    format!("no {}", rungs.join(", no "))
}

/// Abstention reason when the gate emptied a non-empty set on a
/// strict surface: names the attempted rungs plus the gate cause.
/// Returns `None` unless the gate actually emptied the set — a
/// fail-open keep-all is not an abstention and names no reason.
#[must_use]
pub fn abstention_reason(
    gate: &RecallGate,
    attempted: &[super::recall::Rung],
    report: &GateReport,
) -> Option<String> {
    if report.kept > 0 || report.dropped == 0 {
        return None;
    }
    let mut causes = Vec::new();
    if gate.min_matched_terms > 0 {
        causes.push(format!("term floor dropped {}", report.dropped));
    }
    if gate.vector_margin < 1.0 {
        causes.push(format!("vector margin dropped {}", report.dropped));
    }
    if causes.is_empty() {
        causes.push(format!("gate dropped {}", report.dropped));
    }
    let mut attempted_names = Vec::new();
    for rung in attempted {
        attempted_names.push(match rung {
            super::recall::Rung::Precise => "precise",
            super::recall::Rung::Phrase => "phrase",
            super::recall::Rung::Doc => "doc",
            super::recall::Rung::Vector => "vector",
            super::recall::Rung::Verbs => "verbs",
        });
    }
    Some(format!(
        "abstained after {} ({})",
        attempted_names.join(", "),
        causes.join("; ")
    ))
}

/// Gate failure: index faults only. Dropped hits are reported, never
/// errored — an empty kept set is an abstain, not a fault.
#[derive(Debug, thiserror::Error)]
pub enum GateError {
    /// Index fault while fetching hit content.
    #[error("index fault: {0}")]
    Index(#[from] super::index::IndexError),
}

/// Grounded content atoms for one fragment: non-filler query
/// atoms present in the fragment's name, content, or doc. The
/// shared atomizer both sides — never substrings, never filler.
/// The floor counts these; weighted follow-ups rank by them.
#[must_use]
pub fn grounded_atoms(
    name: &str,
    content: &str,
    doc: &str,
    query_terms: &[String],
) -> std::collections::BTreeSet<String> {
    let mut tokens = std::collections::BTreeSet::new();
    for token in common_core::string::tokens_with_camel_subtokens(name)
        .into_iter()
        .chain(common_core::string::tokens_with_camel_subtokens(content))
        .chain(common_core::string::tokens_with_camel_subtokens(doc))
    {
        if !common_core::string::is_filler_word(&token) {
            tokens.insert(token);
        }
    }
    let mut atoms = std::collections::BTreeSet::new();
    for term in query_terms {
        atoms.extend(common_core::string::tokens_with_camel_subtokens(term));
    }
    atoms
        .into_iter()
        .filter(|atom| !common_core::string::is_filler_word(atom) && tokens.contains(atom))
        .collect()
}

/// How many significant query atoms one fragment's evidence
/// mentions: the grounded set's size. The floor counts these.
fn matched_term_count(name: &str, content: &str, doc: &str, query_terms: &[String]) -> usize {
    if query_terms.is_empty() {
        return 0;
    }
    grounded_atoms(name, content, doc, query_terms).len()
}

/// Best finite vector score across vector-routed hits. Non-finite
/// scores read as absent: self-doubt must be a number before it
/// narrows anything.
fn best_vector_score(hits: &[super::recall::RecallHit]) -> Option<f64> {
    hits.iter()
        .filter(|hit| hit.routes.contains(&super::recall::Route::Vector))
        .map(|hit| hit.score)
        .filter(|score| score.is_finite())
        .fold(None, |best: Option<f64>, score| {
            Some(best.map_or(score, |top| top.max(score)))
        })
}

/// Hit evidence for grounding: name plus text plus doc per id,
/// fetched in one query — the set is already limit-cut, so this
/// stays proportional. Doc counts because retrieval matches it: a
/// gate blind to an indexed field drops what indexing added.
fn hit_evidence(
    conn: &rusqlite::Connection,
    hits: &[super::recall::RecallHit],
) -> Result<std::collections::HashMap<String, (String, String, String)>, GateError> {
    let mut statement = conn
        .prepare(
            "SELECT id, symbol_name, content_text, doc FROM fragments WHERE id IN (SELECT value FROM json_each(?1))",
        )
        .map_err(super::index::IndexError::from)?;
    let ids = serde_json::json!(hits.iter().map(|hit| hit.id.clone()).collect::<Vec<_>>());
    let mapped = statement
        .query_map([ids.to_string()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                (
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ),
            ))
        })
        .map_err(super::index::IndexError::from)?;
    let evidence: std::collections::HashMap<String, (String, String, String)> = mapped
        .collect::<Result<_, _>>()
        .map_err(super::index::IndexError::from)?;
    Ok(evidence)
}

/// Rank dropped hits for near-miss reporting: per-hit grounded-atom
/// counts over the same evidence the gate reads, sorted descending
/// with id tiebreak, capped at `limit`. Reporting only — the caller
/// serves nothing from this list, it renders as gaps. Returns display
/// rows shaped `path:symbol (n grounded atoms)`.
#[must_use]
pub fn rank_dropped(
    conn: &rusqlite::Connection,
    hits: &[super::recall::RecallHit],
    query: &str,
    limit: usize,
) -> Vec<String> {
    if hits.is_empty() || limit == 0 {
        return Vec::new();
    }
    let query_terms = super::lemma::expanded_terms(query);
    if query_terms.is_empty() {
        return Vec::new();
    }
    let Ok(evidence) = hit_evidence(conn, hits) else {
        return Vec::new();
    };
    let ids: serde_json::Value =
        serde_json::json!(hits.iter().map(|hit| hit.id.clone()).collect::<Vec<_>>());
    let names: std::collections::HashMap<String, (String, String)> = (|| {
        let mut statement = conn
            .prepare(
                "SELECT id, file_path, symbol_name FROM fragments
                  WHERE id IN (SELECT value FROM json_each(?1))",
            )
            .ok()?;
        let rows = statement
            .query_map([ids.to_string()], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    (row.get::<_, String>(1)?, row.get::<_, String>(2)?),
                ))
            })
            .ok()?;
        rows.collect::<Result<_, _>>().ok()
    })()
    .unwrap_or_default();
    let mut scored: Vec<(usize, String, String)> = hits
        .iter()
        .map(|hit| {
            let (name, content, doc) = evidence
                .get(&hit.id)
                .map(|(name, content, doc)| (name.as_str(), content.as_str(), doc.as_str()))
                .unwrap_or_default();
            let count = matched_term_count(name, content, doc, &query_terms);
            let display = names.get(&hit.id).map_or_else(
                || hit.id.clone(),
                |(path, symbol)| format!("{path}:{symbol}"),
            );
            (count, display, hit.id.clone())
        })
        .collect();
    scored.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.2.cmp(&right.2)));
    scored
        .into_iter()
        .take(limit)
        .filter(|(count, _, _)| *count > 0)
        .map(|(count, display, _)| format!("{display} ({count} grounded atoms)"))
        .collect()
}

/// Strongest content grounding across a hit set: the max over hits
/// of non-filler query atoms the fragment evidence mentions. The
/// resolution-aware abstention reads this, never per-hit floors —
/// one strong hit among weak ones serves; only uniformly weak
/// sets abstain. Missing rows ground nothing (fail-closed).
#[must_use = "grounding is a measurement, never a side effect"]
pub fn max_grounded_atoms(
    conn: &rusqlite::Connection,
    hits: &[super::recall::RecallHit],
    query: &str,
) -> Result<usize, GateError> {
    let query_terms = super::lemma::expanded_terms(query);
    if hits.is_empty() || query_terms.is_empty() {
        return Ok(0);
    }
    let evidence = hit_evidence(conn, hits)?;
    let mut best = 0;
    for hit in hits {
        let (name, content, doc) = evidence
            .get(&hit.id)
            .map(|(name, content, doc)| (name.as_str(), content.as_str(), doc.as_str()))
            .unwrap_or_default();
        best = best.max(matched_term_count(name, content, doc, &query_terms));
    }
    Ok(best)
}

/// Drop ungated hits after fusion. A gate that would drop everything
/// drops nothing when fail-open, and empties honestly when strict.
pub fn apply_gate(
    conn: &rusqlite::Connection,
    hits: Vec<super::recall::RecallHit>,
    query: &str,
    gate: &RecallGate,
) -> Result<(Vec<super::recall::RecallHit>, GateReport), GateError> {
    // Query terms expand the same way the index did: surface plus
    // rule lemmas, so grounding sees what recall saw.
    let query_terms = super::lemma::expanded_terms(query);
    if gate.is_keep_all() || hits.is_empty() || query_terms.is_empty() {
        let kept = hits.len();
        return Ok((hits, GateReport { kept, dropped: 0 }));
    }
    // Hit content for grounding: name plus text plus doc, fetched
    // per hit — the set is already limit-cut, so this stays
    // proportional. Doc counts because retrieval matches it: a
    // gate blind to an indexed field drops what indexing added.
    let evidence = hit_evidence(conn, &hits)?;
    let best = best_vector_score(&hits);
    let mut drop = std::collections::HashSet::new();
    for hit in &hits {
        let (name, content, doc) = evidence
            .get(&hit.id)
            .map(|(name, content, doc)| (name.as_str(), content.as_str(), doc.as_str()))
            .unwrap_or_default();
        if matched_term_count(name, content, doc, &query_terms) < gate.min_matched_terms {
            drop.insert(hit.id.clone());
            continue;
        }
        let vector_only = hit.routes == [super::recall::Route::Vector];
        if vector_only {
            if let (Some(score), Some(top)) = (hit.score.is_finite().then_some(hit.score), best) {
                if score < top - gate.vector_margin {
                    drop.insert(hit.id.clone());
                }
            }
        }
    }
    if !drop.is_empty() && drop.len() >= hits.len() {
        if gate.fail_open {
            let kept = hits.len();
            return Ok((hits, GateReport { kept, dropped: 0 }));
        }
        return Ok((
            Vec::new(),
            GateReport {
                kept: 0,
                dropped: drop.len(),
            },
        ));
    }
    let kept: Vec<super::recall::RecallHit> = hits
        .into_iter()
        .filter(|hit| !drop.contains(&hit.id))
        .collect();
    let report = GateReport {
        kept: kept.len(),
        dropped: drop.len(),
    };
    Ok((kept, report))
}
