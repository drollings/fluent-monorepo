//! Explicit offline scoring: model verdicts over the synced
//! index, persisted hash-keyed with provenance tiers. Never runs
//! inside sync, query, or fix — a human (or the fix loop's future
//! waves) invokes it, and only calibrated bars earn the rows it
//! writes. Machine output on stdout, diagnostics on stderr.
//!
//! Scope discipline (M25 calibration): the model judges semantic
//! match and verbosity only. Aging verdicts belong to the
//! deterministic detectors (M23-calibrated), so docs carrying
//! TODO-family markers are skipped for the model tier — the
//! model flip-flops on them (measured, not assumed). Dead-ref
//! and template judgments ride the deterministic path at serve
//! time; the store holds what inference alone can provide.

use std::collections::BTreeSet;

/// Score every documented fragment without a TODO-family marker:
/// one model verdict each, stored hash-keyed with provenance tiers.
/// Stale index content is safe by construction: every row keys on
/// the content hash of what was judged, so a changed doc orphans
/// its rows instead of serving them. Already-stored rows for the
/// same model are reused, never re-billed (idempotent converge).
/// Drift suspects — symbols whose interface hash moved since the
/// recorded doc hash — are judged with capped code excerpts through
/// the decision role; everything else keeps the v1 JSON prompt.
/// Endpoints resolve with guidance-style precedence (flags, env,
/// workspace file, user file, fail-closed); see
/// [`resolve_score_endpoints`]. Returns the JSON summary.
/// Resolved endpoints for one score run: every value the judges
/// need, with guidance-style precedence already applied (flags,
/// env, workspace file, user file, fail-closed). No step below
/// re-reads flags or config.
pub struct ScoreEndpoints {
    /// Resolved state dir.
    pub state_dir: std::path::PathBuf,
    /// Scoring (chat) base URL.
    pub base_url: String,
    /// Scoring model id.
    pub model: String,
    /// Decision-role base URL.
    pub suspect_base_url: String,
    /// Decision-role model id.
    pub suspect_model: String,
    /// Decision-role timeout from its provider.
    pub suspect_timeout: std::time::Duration,
}

/// Resolve every endpoint the score command needs. `root` doubles
/// as the excerpt tree and the config anchor (the workspace the
/// shared file is read from); absent, the current directory anchors.
pub fn resolve_score_endpoints(
    state_dir: Option<std::path::PathBuf>,
    root: Option<&std::path::Path>,
    model: Option<String>,
    suspect_model: Option<String>,
    base_url: Option<String>,
) -> Result<ScoreEndpoints, String> {
    let anchor = root.map_or_else(
        || std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
        std::path::Path::to_path_buf,
    );
    let config = lodestar_core::config::load_config(&anchor)
        .map_err(|error| format!("config unreadable: {error}"))?;
    let scoring = lodestar_core::config::scoring_endpoint(&config);
    let model = model
        .or_else(|| std::env::var("LODESTAR_OPENAI_MODEL").ok())
        .or_else(|| scoring.as_ref().map(|endpoint| endpoint.model.clone()))
        .ok_or_else(|| {
            "error: model required: pass --model, set LODESTAR_OPENAI_MODEL, or configure models.default".to_string()
        })?;
    let base_url = base_url
        .or_else(|| std::env::var("LODESTAR_OPENAI_BASE_URL").ok())
        .or_else(|| scoring.as_ref().map(|endpoint| endpoint.base_url.clone()))
        .ok_or_else(|| {
            "error: base URL required: pass --base-url, set LODESTAR_OPENAI_BASE_URL, or configure a provider".to_string()
        })?;
    let decision = lodestar_core::config::decision_endpoint(&config);
    let suspect_model = suspect_model
        .or_else(|| std::env::var("LODESTAR_OPENAI_SUSPECT_MODEL").ok())
        .or_else(|| decision.as_ref().map(|endpoint| endpoint.model.clone()))
        .unwrap_or_else(|| "decision".to_string());
    let (suspect_base_url, suspect_timeout) = decision.map_or_else(
        || (base_url.clone(), std::time::Duration::from_secs(30)),
        |endpoint| (endpoint.base_url, endpoint.timeout),
    );
    let state_default = anchor.join("state");
    let state_dir = state_dir
        .or_else(|| std::env::var_os("LODESTAR_STATE_DIR").map(std::path::PathBuf::from));
    let state_dir = match state_dir {
        Some(dir) => lodestar_core::config::resolve_state_dir(
            Some(&dir),
            &anchor,
            state_default.clone(),
        ),
        None => lodestar_core::config::resolve_state_dir(
            config.state_dir.as_ref(),
            &anchor,
            state_default,
        ),
    };
    if !state_dir.is_dir() {
        return Err("error: state dir required: pass --state-dir, set LODESTAR_STATE_DIR, or configure state_dir"
            .to_string());
    }
    Ok(ScoreEndpoints {
        state_dir,
        base_url,
        model,
        suspect_base_url,
        suspect_model,
        suspect_timeout,
    })
}
/// one model verdict each, stored hash-keyed. Stale index content
/// is safe by construction: every row keys on the content hash of
/// what was judged, so a changed doc orphans its rows instead of
/// serving them. Already-stored rows for the same model are
/// reused, never re-billed (idempotent converge). Drift suspects —
/// symbols whose interface hash moved since the recorded doc hash —
/// are judged with capped code excerpts (prompt shape v2) when
/// `root` gives the live tree; without a root every suspect keeps
/// the v1 prompt. Returns the JSON summary.
pub fn serve_score(
    endpoints: &ScoreEndpoints,
    root: Option<&std::path::Path>,
    api_key: &str,
) -> Result<String, String> {
    let state_dir = endpoints.state_dir.as_path();
    let base_url = endpoints.base_url.as_str();
    let model = endpoints.model.as_str();
    let suspect_model = endpoints.suspect_model.as_str();
    let index_path = state_dir.join(lodestar_core::index::INDEX_FILE);
    if !index_path.is_file() {
        return Err(format!(
            "no index at {}: run `lodestar index` first",
            index_path.display()
        ));
    }
    let conn =
        lodestar_core::index::open_readonly(&index_path).map_err(|error| error.to_string())?;
    let mut fragments = conn
        .prepare(
            "SELECT file_path, symbol_name, doc, symbol_kind, start_line, end_line
             FROM fragments ORDER BY file_path ASC, symbol_name ASC",
        )
        .map_err(|error| error.to_string())?;
    let rows: Vec<(String, String, String, String, u32, u32)> = fragments
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        })
        .map_err(|error| error.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string())?;
    let mut names = conn
        .prepare("SELECT DISTINCT symbol_name FROM fragments")
        .map_err(|error| error.to_string())?;
    let known: BTreeSet<String> = names
        .query_map([], |row: &rusqlite::Row| row.get(0))
        .map_err(|error| error.to_string())?
        .collect::<Result<_, _>>()
        .map_err(|error| error.to_string())?;
    // Global existence set: conservative toward Ok on cross-file
    // references (fewer false Stales for the fix loop to trip
    // on); M26 verifies before acting regardless.
    let known_list: Vec<String> = known.into_iter().collect();
    let runner = super::openai::openai_runner(base_url, model, api_key);
    let decide = super::openai::decision_runner(
        &endpoints.suspect_base_url,
        suspect_model,
        endpoints.suspect_timeout,
    );
    let scores =
        lodestar_core::scores::open_scores(state_dir).map_err(|error| error.to_string())?;
    let mut scored = 0usize;
    let mut unjudged = 0usize;
    let mut skipped_docless = 0usize;
    let mut skipped_todo = 0usize;
    let mut reused = 0usize;
    let mut shaped_v2 = 0usize;
    let recorded = lodestar_core::sync::load_recorded_receipts(state_dir);
    for (path, name, doc, kind, start_line, end_line) in &rows {
        if doc.is_empty() {
            skipped_docless += 1;
            continue;
        }
        if !lodestar_core::detectors::todo_markers(doc).is_empty() {
            skipped_todo += 1;
            continue;
        }
        let doc_hash = lodestar_core::detectors::doc_hash(doc);
        // Drift suspects earn code excerpts: the interface hash moved
        // since a recorded row with the same doc hash. Any missing
        // piece (unknown kind, unreadable tree, no root) falls back
        // to the v1 prompt — context is earned, never assumed.
        let current_iface =
            lodestar_core::sync::interface_hash_for(kind, name, *start_line, *end_line);
        let suspect = current_iface.as_deref().is_some_and(|current| {
            recorded
                .get(&(path.clone(), name.clone()))
                .is_some_and(|rows| {
                    rows.iter().any(|(recorded_iface, recorded_doc)| {
                        lodestar_core::detectors::signature_drifted(
                            recorded_iface,
                            current,
                            recorded_doc.as_deref(),
                            Some(doc_hash.as_str()),
                        )
                    })
                })
        });
        let excerpts: Vec<String> = if suspect {
            match root {
                Some(home) => vec![lodestar_core::scoring::code_excerpt(
                    path,
                    &std::fs::read_to_string(home.join(path)).unwrap_or_default(),
                    *start_line,
                    *end_line,
                )],
                None => Vec::new(),
            }
        } else {
            Vec::new()
        };
        // Drift suspects ride the decision role with code in state;
        // everything else keeps the calibrated JSON prompt. The
        // judging model and expected shape key the cache read: a
        // model bump, a shape bump, or a doc edit all miss, so a hit
        // always serves the recorded model judging the live doc
        // under the live shape. Cross-model rows never mix — the
        // partition is the key, not caller discipline.
        let use_decision =
            suspect && excerpts.iter().any(|excerpt| !excerpt.trim().is_empty());
        if use_decision {
            shaped_v2 += 1;
        }
        let judging_model = if use_decision { suspect_model } else { model };
        let expected_shape = if use_decision {
            lodestar_core::scoring::SCORING_PROMPT_SHAPE_V2
        } else {
            1
        };
        match lodestar_core::scores::get_score(
            &scores,
            &doc_hash,
            path,
            name,
            lodestar_core::scores::ScoreSource::Model,
            judging_model,
            expected_shape,
        ) {
            Ok(Some(_)) => {
                reused += 1;
                continue;
            }
            Ok(None) => {}
            Err(fault) => return Err(fault.to_string()),
        }
        let outcome = if use_decision {
            lodestar_core::scoring::score_comment_with_decision(
                doc,
                &known_list,
                &excerpts,
                &decide,
            )
        } else {
            lodestar_core::scoring::score_comment_with_context_and_code(
                doc,
                &known_list,
                &excerpts,
                &runner,
            )
        };
        match outcome {
            lodestar_core::scoring::ScoringOutcome::Scored(score) => {
                lodestar_core::scores::upsert_score(
                    &scores,
                    &lodestar_core::scores::ScoreRecord {
                        doc_hash,
                        file_path: path.clone(),
                        symbol_name: name.clone(),
                        source: lodestar_core::scores::ScoreSource::Model,
                        verdict: score.verdict,
                        confidence: Some(score.confidence),
                        model: judging_model.to_string(),
                        prompt_shape: expected_shape,
                        spans_json: serde_json::to_string(
                            &score
                                .spans
                                .iter()
                                .map(|span| {
                                    serde_json::json!({
                                        "start_line": span.start_line,
                                        "end_line": span.end_line,
                                    })
                                })
                                .collect::<Vec<_>>(),
                        )
                        .unwrap_or_else(|_| "[]".to_string()),
                        note: score.note.clone(),
                        scored_at: now_unix(),
                    },
                )
                .map_err(|error| error.to_string())?;
                scored += 1;
            }
            lodestar_core::scoring::ScoringOutcome::Unjudged(_) => {
                unjudged += 1;
            }
        }
    }
    Ok(serde_json::json!({
        "scored": scored,
        "unjudged": unjudged,
        "skipped_undocumented": skipped_docless,
        "skipped_todo_marked": skipped_todo,
        "reused": reused,
        "shaped_v2": shaped_v2,
    })
    .to_string())
}

/// Wall-clock seconds for the scored-at stamp. Scoring runs are
/// explicit offline commands, never hermetic tests, so wall time
/// here cannot flake a gate.
fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or_default()
}
