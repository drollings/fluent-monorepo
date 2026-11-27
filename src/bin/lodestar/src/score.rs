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
/// one model verdict each, stored hash-keyed. Stale index content
/// is safe by construction: every row keys on the content hash of
/// what was judged, so a changed doc orphans its rows instead of
/// serving them. Already-stored rows for the same model are
/// reused, never re-billed (idempotent converge). Returns the
/// JSON summary.
pub fn serve_score(
    state_dir: &std::path::Path,
    base_url: &str,
    model: &str,
    api_key: &str,
) -> Result<String, String> {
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
            "SELECT file_path, symbol_name, doc FROM fragments ORDER BY file_path ASC, symbol_name ASC",
        )
        .map_err(|error| error.to_string())?;
    let rows: Vec<(String, String, String)> = fragments
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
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
    let scores =
        lodestar_core::scores::open_scores(state_dir).map_err(|error| error.to_string())?;
    let mut scored = 0usize;
    let mut unjudged = 0usize;
    let mut skipped_docless = 0usize;
    let mut skipped_todo = 0usize;
    let mut reused = 0usize;
    for (path, name, doc) in &rows {
        if doc.is_empty() {
            skipped_docless += 1;
            continue;
        }
        if !lodestar_core::detectors::todo_markers(doc).is_empty() {
            skipped_todo += 1;
            continue;
        }
        let doc_hash = lodestar_core::detectors::doc_hash(doc);
        match lodestar_core::scores::get_score(
            &scores,
            &doc_hash,
            path,
            name,
            lodestar_core::scores::ScoreSource::Model,
        ) {
            Ok(Some(existing)) if existing.model == model => {
                reused += 1;
                continue;
            }
            Ok(_) => {}
            Err(fault) => return Err(fault.to_string()),
        }
        match lodestar_core::scoring::score_comment_with_context(doc, &known_list, &runner) {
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
                        model: model.to_string(),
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
