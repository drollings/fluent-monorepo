//! Earned-persistence store: hash-keyed comment verdicts with
//! provenance tiers. Written only by explicit offline commands,
//! never by sync, query, or the fix loop — freshness never
//! depends on inference, and inference never runs in a default
//! path. Reads are hermetic SQLite; the store survives index
//! rebuilds because it lives beside the index, never inside it.

use std::path::Path;

/// Scores file inside the sync state dir, beside (never inside)
// the derived index it annotates.
pub const SCORES_FILE: &str = "scores.db";

/// Verdict provenance: deterministic rules first, model verdicts
/// where rules cannot decide (never the reverse). Stored per row
/// so consumers can gate on tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScoreSource {
    /// Deterministic detector verdict.
    Rule,
    /// OpenAI-endpoint model verdict.
    Model,
}

impl ScoreSource {
    /// Stable row spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            ScoreSource::Rule => "rule",
            ScoreSource::Model => "model",
        }
    }

    /// Parse a stored spelling back; unknown strings fail closed.
    pub fn parse(text: &str) -> Option<ScoreSource> {
        match text {
            "rule" => Some(ScoreSource::Rule),
            "model" => Some(ScoreSource::Model),
            _ => None,
        }
    }
}

/// One persisted verdict: hash-keyed identity plus the verdict,
/// its calibration, and its provenance. Rule rows carry no
/// confidence (binary bars, not probabilities); model rows carry
/// the reported self-doubt the calibration measured. The cache key
/// is `(doc_hash, file, symbol, source, model)` plus the prompt
/// shape: a model bump, a shape bump, or a doc edit all miss, so a
/// hit always serves the live shape judged by the recorded model
/// on the live doc.
#[derive(Debug, Clone, PartialEq)]
pub struct ScoreRecord {
    /// Content hash of the judged doc (receipt-grade fingerprint).
    pub doc_hash: String,
    /// Workspace-relative owning file.
    pub file_path: String,
    /// Owning symbol name.
    pub symbol_name: String,
    /// Which tier produced this verdict.
    pub source: ScoreSource,
    /// Closed verdict.
    pub verdict: super::scoring::ClosedVerdict,
    /// Reported confidence (`None` for rule verdicts).
    pub confidence: Option<f64>,
    /// Model id (`""` for rule verdicts). Part of the key:
    /// cross-model rows never mix, by construction.
    pub model: String,
    /// Prompt shape that produced this verdict (1 for the frozen
    /// JSON prompt, 2 for the excerpt-carrying decision state).
    /// Part of the read contract: a shape bump busts the cache.
    pub prompt_shape: u32,
    /// Cited spans, JSON-encoded (may be `[]`).
    pub spans_json: String,
    /// Short note (rule name or model note).
    pub note: String,
    /// Unix epoch seconds at scoring time.
    pub scored_at: i64,
}

/// Store failure: SQLite faults only. Missing rows are `None`,
/// never errors — absence means unjudged, not stale.
#[derive(Debug, thiserror::Error)]
pub enum ScoresError {
    /// SQLite fault.
    #[error("scores fault: {0}")]
    Db(String),
}

impl From<rusqlite::Error> for ScoresError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Db(error.to_string())
    }
}

/// Open (creating) the scores store: WAL snapshot reads, one
/// table, applied once. Migrates the pre-partition schema
/// (four-column key, no shape) forward with data intact: old rows
/// read as shape 1, the frozen JSON prompt. The state dir itself
/// must already exist (init owns it); only the file is created
/// here.
pub fn open_scores(state_dir: &Path) -> Result<rusqlite::Connection, ScoresError> {
    let conn = fluent_db::sqlite::open_wal(&state_dir.join(SCORES_FILE))
        .map_err(|error| ScoresError::Db(error.to_string()))?;
    let table_exists: bool = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'model_scores'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .is_ok_and(|count| count > 0);
    let has_shape: bool = table_exists
        && conn
            .prepare("SELECT prompt_shape FROM model_scores LIMIT 0")
            .is_ok();
    if table_exists && !has_shape {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS model_scores_new(
               doc_hash TEXT NOT NULL,
               file_path TEXT NOT NULL,
               symbol_name TEXT NOT NULL,
               source TEXT NOT NULL,
               verdict TEXT NOT NULL,
               confidence REAL,
               model TEXT NOT NULL DEFAULT '',
               spans_json TEXT NOT NULL DEFAULT '[]',
               note TEXT NOT NULL DEFAULT '',
               scored_at INTEGER NOT NULL,
               prompt_shape INTEGER NOT NULL DEFAULT 1,
               PRIMARY KEY (doc_hash, file_path, symbol_name, source, model)
             );
             INSERT OR IGNORE INTO model_scores_new
               (doc_hash, file_path, symbol_name, source, verdict, confidence,
                model, spans_json, note, scored_at, prompt_shape)
               SELECT doc_hash, file_path, symbol_name, source, verdict, confidence,
                model, spans_json, note, scored_at, 1 FROM model_scores;
             DROP TABLE IF EXISTS model_scores;
             ALTER TABLE model_scores_new RENAME TO model_scores;",
        )?;
    }
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS model_scores(
           doc_hash TEXT NOT NULL,
           file_path TEXT NOT NULL,
           symbol_name TEXT NOT NULL,
           source TEXT NOT NULL,
           verdict TEXT NOT NULL,
           confidence REAL,
           model TEXT NOT NULL DEFAULT '',
           spans_json TEXT NOT NULL DEFAULT '[]',
           note TEXT NOT NULL DEFAULT '',
           scored_at INTEGER NOT NULL,
           prompt_shape INTEGER NOT NULL DEFAULT 1,
           PRIMARY KEY (doc_hash, file_path, symbol_name, source, model)
         )",
    )?;
    Ok(conn)
}

fn row_of(row: &rusqlite::Row<'_>) -> rusqlite::Result<ScoreRecord> {
    let source_text: String = row.get(3)?;
    let verdict_text: String = row.get(4)?;
    Ok(ScoreRecord {
        doc_hash: row.get(0)?,
        file_path: row.get(1)?,
        symbol_name: row.get(2)?,
        source: ScoreSource::parse(&source_text).ok_or(rusqlite::Error::InvalidColumnType(
            3,
            "source".to_string(),
            rusqlite::types::Type::Text,
        ))?,
        verdict: match verdict_text.as_str() {
            "stale" => super::scoring::ClosedVerdict::Stale,
            "ok" => super::scoring::ClosedVerdict::Ok,
            "verbose" => super::scoring::ClosedVerdict::Verbose,
            _ => {
                return Err(rusqlite::Error::InvalidColumnType(
                    4,
                    "verdict".to_string(),
                    rusqlite::types::Type::Text,
                ))
            }
        },
        confidence: row.get(5)?,
        model: row.get(6)?,
        spans_json: row.get(7)?,
        note: row.get(8)?,
        scored_at: row.get(9)?,
        prompt_shape: row.get(10)?,
    })
}

/// Idempotent write: same full key re-scored converges to the
/// latest row (re-backfill converges by construction, never
/// duplicates). Cross-model and cross-shape rows coexist — the key
/// carries both, so a write never clobbers a foreign row.
pub fn upsert_score(conn: &rusqlite::Connection, record: &ScoreRecord) -> Result<(), ScoresError> {
    conn.execute(
        "INSERT OR REPLACE INTO model_scores
         (doc_hash, file_path, symbol_name, source, verdict, confidence,
          model, spans_json, note, scored_at, prompt_shape)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        rusqlite::params![
            record.doc_hash,
            record.file_path,
            record.symbol_name,
            record.source.as_str(),
            match record.verdict {
                super::scoring::ClosedVerdict::Stale => "stale",
                super::scoring::ClosedVerdict::Ok => "ok",
                super::scoring::ClosedVerdict::Verbose => "verbose",
            },
            record.confidence,
            record.model,
            record.spans_json,
            record.note,
            record.scored_at,
            record.prompt_shape,
        ],
    )?;
    Ok(())
}

/// One row by full cache key, or `None` when unjudged. The key is
/// `(doc_hash, file, symbol, source, model)` plus the expected
/// prompt shape — a model bump, a shape bump, or a doc edit all
/// miss by construction, so a hit always serves the recorded model
/// judging the live doc under the live shape. Missing rows are
/// `None`, never errors — absence means unjudged, not stale.
pub fn get_score(
    conn: &rusqlite::Connection,
    doc_hash: &str,
    file: &str,
    symbol: &str,
    source: ScoreSource,
    model: &str,
    prompt_shape: u32,
) -> Result<Option<ScoreRecord>, ScoresError> {
    let mut statement = conn.prepare(
        "SELECT doc_hash, file_path, symbol_name, source, verdict, confidence,
                model, spans_json, note, scored_at, prompt_shape
         FROM model_scores
         WHERE doc_hash = ?1 AND file_path = ?2 AND symbol_name = ?3
           AND source = ?4 AND model = ?5 AND prompt_shape = ?6",
    )?;
    let mut mapped = statement.query_map(
        rusqlite::params![
            doc_hash,
            file,
            symbol,
            source.as_str(),
            model,
            prompt_shape
        ],
        row_of,
    )?;
    Ok(mapped.next().transpose()?)
}

/// Latest-shape row for a key: the newest prompt shape wins,
/// regardless of model. The fix loop's unfiltered read path —
/// newer judgments supersede older shapes for the same doc, while
/// the model-scoped [`get_score`] stays the hard partition.
pub fn get_score_latest_shape(
    conn: &rusqlite::Connection,
    doc_hash: &str,
    file: &str,
    symbol: &str,
    source: ScoreSource,
    model: Option<&str>,
) -> Result<Option<ScoreRecord>, ScoresError> {
    let mut statement = conn.prepare(
        "SELECT doc_hash, file_path, symbol_name, source, verdict, confidence,
                model, spans_json, note, scored_at, prompt_shape
         FROM model_scores
         WHERE doc_hash = ?1 AND file_path = ?2 AND symbol_name = ?3 AND source = ?4
           AND (?5 IS NULL OR model = ?5)
         ORDER BY prompt_shape DESC, scored_at DESC LIMIT 1",
    )?;
    let mut mapped = statement.query_map(
        rusqlite::params![
            doc_hash,
            file,
            symbol,
            source.as_str(),
            model
        ],
        row_of,
    )?;
    Ok(mapped.next().transpose()?)
}

/// Every score for one file, in symbol order: the fix loop's
/// per-file read path (one query, no per-symbol round trips).
pub fn scores_for_file(
    conn: &rusqlite::Connection,
    file: &str,
) -> Result<Vec<ScoreRecord>, ScoresError> {
    let mut statement = conn.prepare(
        "SELECT doc_hash, file_path, symbol_name, source, verdict, confidence,
                model, spans_json, note, scored_at, prompt_shape
         FROM model_scores WHERE file_path = ?1 ORDER BY symbol_name ASC",
    )?;
    let mapped = statement.query_map([file], row_of)?;
    mapped.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}
