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
    /// Whether the naming pass may empty the kept set. Read only by
    /// that pass — `apply_gate` never names, so it never reads this.
    pub require_subject_naming: bool,
}

impl Default for RecallGate {
    fn default() -> Self {
        Self {
            min_matched_terms: 0,
            vector_margin: 1.0,
            fail_open: true,
            require_subject_naming: false,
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
/// from the surface. One mapping, no per-call-site derivation. The
/// naming pass stays off everywhere until its calibration earns it.
#[must_use]
pub fn policy_for_surface(query_terms: usize, surface: Surface) -> RecallGate {
    let floor = scaled_min_terms(query_terms);
    match surface {
        Surface::Search | Surface::Mcp => RecallGate {
            min_matched_terms: floor,
            vector_margin: 1.0,
            fail_open: false,
            require_subject_naming: false,
        },
        Surface::Vector => RecallGate {
            min_matched_terms: floor,
            vector_margin: 1.0,
            fail_open: true,
            require_subject_naming: false,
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

/// Resolved subject atoms for the naming meter: the intent
/// target's atoms when they name anything, else the query's
/// expanded terms — the same set the gate grounds on. Filler-only
/// targets ("which", "a") fall through: frame words are never
/// subjects. One atomizer for both seats, filler-blind throughout.
#[must_use]
pub fn subject_atoms(query: &str, target: Option<&str>) -> Vec<String> {
    if let Some(name) = target.filter(|name| !name.trim().is_empty()) {
        let mut atoms = std::collections::BTreeSet::new();
        for token in common_core::string::tokens_with_camel_subtokens(name) {
            if !common_core::string::is_filler_word(&token) {
                atoms.insert(token);
            }
        }
        if !atoms.is_empty() {
            return atoms.into_iter().collect();
        }
    }
    super::lemma::expanded_terms(query)
}

/// Subject-naming coverage of one hit set: the fraction of hits
/// whose symbol, verified edge names, or doc shares an atom with
/// the subject. Evidence is names plus verified edges plus doc —
/// never denormalized related-name text. Empty sets cover nothing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SubjectCoverage {
    /// Hits examined.
    pub examined: usize,
    /// Hits naming the subject.
    pub naming: usize,
    /// Naming fraction (`0.0` when empty).
    pub fraction: f64,
}

/// Verified edge names around fragments: outgoing callees matched
/// by (file, enclosing symbol) plus incoming callers matched by
/// callee name. One query pair — every naming reader composes this,
/// never a second derivation.
fn verified_edges(
    conn: &rusqlite::Connection,
    id_file: &std::collections::HashMap<String, (String, String)>,
) -> Result<std::collections::HashMap<String, Vec<String>>, GateError> {
    let pairs: Vec<serde_json::Value> = id_file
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
    let mut outgoing: std::collections::HashMap<(String, String), Vec<String>> =
        std::collections::HashMap::new();
    for row in rows {
        let (path, caller, callee): (String, Option<String>, String) =
            row.map_err(super::index::IndexError::from)?;
        if let Some(caller) = caller {
            outgoing.entry((path, caller)).or_default().push(callee);
        }
    }
    let names: std::collections::BTreeSet<&str> =
        id_file.values().map(|(_, name)| name.as_str()).collect();
    let names_json: serde_json::Value = serde_json::json!(names.into_iter().collect::<Vec<_>>());
    let mut incoming_statement = conn
        .prepare(
            "SELECT callee, caller_symbol FROM calls
              WHERE callee IN (SELECT value FROM json_each(?1))
                AND caller_symbol IS NOT NULL",
        )
        .map_err(super::index::IndexError::from)?;
    let incoming_rows = incoming_statement
        .query_map([names_json.to_string()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(super::index::IndexError::from)?;
    let mut incoming: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    for row in incoming_rows {
        let (callee, caller): (String, String) = row.map_err(super::index::IndexError::from)?;
        incoming.entry(callee).or_default().push(caller);
    }
    let mut edge_names: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    for (id, (path, name)) in id_file {
        let mut edges = Vec::new();
        if let Some(callees) = outgoing.get(&(path.clone(), name.clone())) {
            edges.extend(callees.iter().cloned());
        }
        if let Some(callers) = incoming.get(name) {
            edges.extend(callers.iter().cloned());
        }
        edge_names.insert(id.clone(), edges);
    }
    Ok(edge_names)
}

/// Coverage of a hit set against the resolved subject. Pure over
/// the index — same bytes, same fraction.
pub fn subject_coverage(
    conn: &rusqlite::Connection,
    hits: &[super::recall::RecallHit],
    query: &str,
    target: Option<&str>,
) -> Result<SubjectCoverage, GateError> {
    let coverage = SubjectCoverage {
        examined: hits.len(),
        naming: 0,
        fraction: 0.0,
    };
    if hits.is_empty() {
        return Ok(coverage);
    }
    let subject = subject_atoms(query, target);
    if subject.is_empty() {
        return Ok(coverage);
    }
    let ids: serde_json::Value =
        serde_json::json!(hits.iter().map(|hit| hit.id.clone()).collect::<Vec<_>>());
    let mut id_rows = conn
        .prepare(
            "SELECT id, file_path, symbol_name, doc FROM fragments
              WHERE id IN (SELECT value FROM json_each(?1))",
        )
        .map_err(super::index::IndexError::from)?;
    let id_name: std::collections::HashMap<String, (String, String, String)> = id_rows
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
        .map_err(super::index::IndexError::from)?
        .collect::<Result<_, _>>()
        .map_err(super::index::IndexError::from)?;
    let id_file: std::collections::HashMap<String, (String, String)> = id_name
        .iter()
        .map(|(id, (path, name, _))| (id.clone(), (path.clone(), name.clone())))
        .collect();
    let edge_names = verified_edges(conn, &id_file)?;
    let mut naming = 0;
    for hit in hits {
        let (symbol, doc) = match id_name.get(&hit.id) {
            Some((_, symbol, doc)) => (symbol.as_str(), doc.as_str()),
            None => ("", ""),
        };
        let edge_text: String = edge_names
            .get(&hit.id)
            .map_or_else(String::new, |edges| edges.join(" "));
        if !grounded_atoms(symbol, &edge_text, doc, &subject).is_empty() {
            naming += 1;
        }
    }
    Ok(SubjectCoverage {
        examined: hits.len(),
        naming,
        fraction: naming as f64 / hits.len() as f64,
    })
}

/// One audited hit: grounded counts under gate evidence beside
/// counts under stripped evidence (symbol, verified edges, doc).
/// Junk grounds enriched-only; goldens ground both ways.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroundingAuditRow {
    /// Fragment id.
    pub id: String,
    /// Atoms grounded with related-name/lemma appendages.
    pub enriched: usize,
    /// Atoms grounded without them.
    pub stripped: usize,
}

/// Enriched-vs-stripped grounding audit for one hit set. Pure —
/// same bytes, same rows. Reports alongside the gate; narrows
/// nothing. Determinism is pinned, not assumed.
#[must_use = "the audit is evidence, never a side effect"]
pub fn grounding_audit(
    conn: &rusqlite::Connection,
    hits: &[super::recall::RecallHit],
    query: &str,
) -> Result<Vec<GroundingAuditRow>, GateError> {
    let terms = super::lemma::expanded_terms(query);
    if hits.is_empty() || terms.is_empty() {
        return Ok(Vec::new());
    }
    let evidence = hit_evidence(conn, hits)?;
    let files: std::collections::HashMap<String, (String, String)> = {
        let ids: serde_json::Value =
            serde_json::json!(hits.iter().map(|hit| hit.id.clone()).collect::<Vec<_>>());
        let mut id_rows = conn
            .prepare(
                "SELECT id, file_path, symbol_name FROM fragments
                  WHERE id IN (SELECT value FROM json_each(?1))",
            )
            .map_err(super::index::IndexError::from)?;
        let mapped = id_rows
            .query_map([ids.to_string()], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    (row.get::<_, String>(1)?, row.get::<_, String>(2)?),
                ))
            })
            .map_err(super::index::IndexError::from)?;
        mapped
            .collect::<Result<_, _>>()
            .map_err(super::index::IndexError::from)?
    };
    let id_name: std::collections::HashMap<String, (String, String)> = files;
    let edge_names = verified_edges(conn, &id_name)?;
    let mut rows = Vec::new();
    for hit in hits {
        let (name, content, doc) = evidence
            .get(&hit.id)
            .map(|(name, content, doc)| (name.as_str(), content.as_str(), doc.as_str()))
            .unwrap_or_default();
        let enriched = grounded_atoms(name, content, doc, &terms).len();
        let edge_text: String = edge_names
            .get(&hit.id)
            .map_or_else(String::new, |edges| edges.join(" "));
        let stripped = grounded_atoms(name, &edge_text, doc, &terms).len();
        rows.push(GroundingAuditRow {
            id: hit.id.clone(),
            enriched,
            stripped,
        });
    }
    Ok(rows)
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

/// Honest-abstention outcome: what the naming pass did, for logs
/// and calibration reports. Travels beside the gate report —
/// never inside the keep/drop math until earned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NamingReport {
    /// Hits examined.
    pub examined: usize,
    /// Hits naming the subject.
    pub naming: usize,
    /// Whether the pass emptied a non-empty kept set.
    pub abstained: bool,
}

/// Abstain unless the kept set names the subject: kept sets naming
/// nothing are served empty. Disabled (or fail-open, or empty input)
/// replays the input exactly — the route layer calls this
/// unconditionally, so off means byte-identical serving. The verdict
/// target selects the subject; without one the query terms do.
pub fn apply_naming_abstention(
    conn: &rusqlite::Connection,
    kept: Vec<super::recall::RecallHit>,
    query: &str,
    target: Option<&str>,
    gate: &RecallGate,
) -> Result<(Vec<super::recall::RecallHit>, NamingReport), GateError> {
    let report = NamingReport {
        examined: kept.len(),
        naming: kept.len(),
        abstained: false,
    };
    if !gate.require_subject_naming || gate.fail_open || kept.is_empty() {
        return Ok((kept, report));
    }
    let coverage = subject_coverage(conn, &kept, query, target)?;
    if coverage.naming > 0 {
        return Ok((
            kept,
            NamingReport {
                examined: coverage.examined,
                naming: coverage.naming,
                abstained: false,
            },
        ));
    }
    Ok((
        Vec::new(),
        NamingReport {
            examined: coverage.examined,
            naming: 0,
            abstained: true,
        },
    ))
}
