//! Guidance P1 schema: fragment/capability/summary/answer/graph tables.
//!
//! Moved verbatim from `search-vector`: same DDL text, so existing `.db`
//! files behave unchanged. Runs after the generic node schema on the same
//! handle via [`GuidanceSearchDb`](super::GuidanceSearchDb).

use fluent_db::error::DbError;
use fluent_db::store::SqliteStore;

use super::VectorDbError;

/// Guidance P1 fragment/capability/summary/answer/graph tables plus every
/// migrate-on-open ensure. Runs after the generic schema on the same
/// handle; same DDL text, so existing `.db` files behave unchanged.
pub(crate) fn init_guidance_schema(store: &SqliteStore) -> Result<(), VectorDbError> {
    store.with_conn(|conn| {
            fluent_db::sqlite::run_batch(
                conn,
                "CREATE TABLE IF NOT EXISTS sync_state (
                     key TEXT PRIMARY KEY,
                     value TEXT NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS files (
                     id TEXT PRIMARY KEY,
                     absolute_path TEXT NOT NULL,
                     relative_path TEXT NOT NULL,
                     root_path TEXT NOT NULL,
                     size_bytes INTEGER NOT NULL DEFAULT 0,
                     last_modified_time INTEGER NOT NULL DEFAULT 0,
                     kind TEXT,
                     format TEXT NOT NULL DEFAULT ''
                 );
                 CREATE TABLE IF NOT EXISTS fragments (
                     id TEXT PRIMARY KEY,
                     grp TEXT,
                     file_id TEXT NOT NULL,
                     range_json TEXT NOT NULL DEFAULT '{}',
                     content_kind TEXT NOT NULL DEFAULT 'text',
                     content_text TEXT,
                     cjk_text TEXT NOT NULL DEFAULT '',
                     symbol_type TEXT,
                     symbol_name TEXT,
                     scope TEXT,
                     signature TEXT,
                     doc TEXT,
                     modifiers TEXT NOT NULL DEFAULT '',
                      heading TEXT,
                      heading_level INTEGER,
                      embedding BLOB,
                      embedding_q8 BLOB
                  );
                 CREATE INDEX IF NOT EXISTS idx_frag_file ON fragments(file_id);
                 CREATE INDEX IF NOT EXISTS idx_frag_group ON fragments(grp);
                 CREATE INDEX IF NOT EXISTS idx_frag_symbol ON fragments(symbol_name);
                 CREATE VIRTUAL TABLE IF NOT EXISTS fragments_fts USING fts5(
                     content_text, symbol_name, doc, cjk_text,
                     tokenize='unicode61 remove_diacritics 2',
                     content='fragments', content_rowid='rowid');
                CREATE TABLE IF NOT EXISTS fragment_lemmas (
                    fragment_rowid INTEGER NOT NULL,
                    lemma_id INTEGER NOT NULL,
                    confidence REAL NOT NULL DEFAULT 1.0,
                    PRIMARY KEY (fragment_rowid, lemma_id)
                ) WITHOUT ROWID;
                CREATE INDEX IF NOT EXISTS idx_lemmas_lemma ON fragment_lemmas(lemma_id);
                CREATE TABLE IF NOT EXISTS lemma_terms (
                    id INTEGER PRIMARY KEY,
                    lemma TEXT NOT NULL UNIQUE
                );
                CREATE TABLE IF NOT EXISTS phrase_terms (
                    id INTEGER PRIMARY KEY,
                    phrase TEXT NOT NULL UNIQUE
                );
                CREATE TABLE IF NOT EXISTS concept_vectors (
                    fragment_rowid INTEGER NOT NULL PRIMARY KEY,
                    file_id TEXT NOT NULL,
                    q8 BLOB NOT NULL
                ) WITHOUT ROWID;
                CREATE TABLE IF NOT EXISTS fragment_phrases (
                    fragment_rowid INTEGER NOT NULL,
                    phrase_id INTEGER NOT NULL,
                    file_id TEXT NOT NULL,
                    kind TEXT NOT NULL DEFAULT '',
                    PRIMARY KEY (fragment_rowid, phrase_id)
                ) WITHOUT ROWID;
                CREATE INDEX IF NOT EXISTS idx_phrases_phrase ON fragment_phrases(phrase_id);
                CREATE INDEX IF NOT EXISTS idx_phrases_file ON fragment_phrases(file_id);
                CREATE TABLE IF NOT EXISTS graph_edges (
                    importer TEXT NOT NULL,
                    specifier TEXT NOT NULL,
                    resolved TEXT,
                    PRIMARY KEY (importer, specifier));
                CREATE INDEX IF NOT EXISTS idx_graph_edges_importer ON graph_edges(importer);
                CREATE INDEX IF NOT EXISTS idx_graph_edges_resolved ON graph_edges(resolved);
                CREATE TABLE IF NOT EXISTS graph_symbols (
                    name TEXT NOT NULL,
                    file TEXT NOT NULL,
                    calls_json TEXT NOT NULL DEFAULT '[]',
                    PRIMARY KEY (name, file));
                CREATE INDEX IF NOT EXISTS idx_graph_symbols_name ON graph_symbols(name);
                CREATE INDEX IF NOT EXISTS idx_graph_symbols_file ON graph_symbols(file);
                CREATE TABLE IF NOT EXISTS symbols (
                    symbol_id TEXT PRIMARY KEY,
                    file_id TEXT NOT NULL,
                    name TEXT,
                    scope TEXT,
                    interface_hash TEXT NOT NULL DEFAULT '');
                CREATE INDEX IF NOT EXISTS idx_symbols_file ON symbols(file_id);
                CREATE INDEX IF NOT EXISTS idx_symbols_name ON symbols(name);
                CREATE TABLE IF NOT EXISTS fragment_summaries (
                    fragment_id TEXT PRIMARY KEY,
                    comment_hash TEXT NOT NULL,
                    model TEXT NOT NULL,
                    prompt_version INTEGER NOT NULL,
                    temperature REAL NOT NULL,
                    seed INTEGER NOT NULL,
                    summary TEXT NOT NULL,
                    status TEXT NOT NULL,
                    generated_at INTEGER NOT NULL DEFAULT 0,
                    authorized INTEGER NOT NULL DEFAULT 0);
                CREATE INDEX IF NOT EXISTS idx_summaries_authorized ON fragment_summaries(authorized);
                CREATE VIRTUAL TABLE IF NOT EXISTS fragment_summaries_fts USING fts5(
                    summary,
                    tokenize='unicode61 remove_diacritics 2',
                    content='fragment_summaries', content_rowid='rowid');
                CREATE TABLE IF NOT EXISTS capabilities (
                    id TEXT PRIMARY KEY,
                    project TEXT NOT NULL DEFAULT '',
                    crate_name TEXT NOT NULL DEFAULT '',
                    domain TEXT NOT NULL DEFAULT '',
                    title TEXT NOT NULL DEFAULT '',
                    purpose TEXT NOT NULL DEFAULT '',
                    predicate TEXT NOT NULL DEFAULT '',
                    roles_json TEXT NOT NULL DEFAULT '[]',
                    keywords_json TEXT NOT NULL DEFAULT '[]',
                    code_paths_json TEXT NOT NULL DEFAULT '[]',
                    symbols_json TEXT NOT NULL DEFAULT '[]',
                    source_path TEXT NOT NULL DEFAULT '',
                    anchor TEXT NOT NULL DEFAULT '',
                    content_hash TEXT NOT NULL DEFAULT '',
                    model TEXT NOT NULL DEFAULT '',
                    prompt_version INTEGER NOT NULL DEFAULT 0,
                    origin TEXT NOT NULL DEFAULT '',
                    corpus_hash TEXT NOT NULL DEFAULT '',
                    status TEXT NOT NULL DEFAULT 'ready',
                    gap_reason TEXT,
                    generated_at INTEGER NOT NULL DEFAULT 0);
                CREATE INDEX IF NOT EXISTS idx_capabilities_source ON capabilities(source_path);
                CREATE VIRTUAL TABLE IF NOT EXISTS capabilities_fts USING fts5(
                    title, purpose, predicate, keywords_json,
                    tokenize='unicode61 remove_diacritics 2',
                    content='capabilities', content_rowid='rowid');
                CREATE TABLE IF NOT EXISTS project_cards (
                    key TEXT PRIMARY KEY,
                    kind TEXT NOT NULL DEFAULT '',
                    title TEXT NOT NULL DEFAULT '',
                    body TEXT NOT NULL DEFAULT '',
                    source_path TEXT NOT NULL DEFAULT '',
                    anchor TEXT NOT NULL DEFAULT '',
                    aliases_json TEXT NOT NULL DEFAULT '[]',
                    code_paths_json TEXT NOT NULL DEFAULT '[]',
                    symbols_json TEXT NOT NULL DEFAULT '[]',
                    content_hash TEXT NOT NULL DEFAULT '',
                    generated_at INTEGER NOT NULL DEFAULT 0);
                CREATE VIRTUAL TABLE IF NOT EXISTS project_cards_fts USING fts5(
                    title, body, aliases_json,
                    tokenize='unicode61 remove_diacritics 2',
                    content='project_cards', content_rowid='rowid');
                CREATE TABLE IF NOT EXISTS capability_lemmas (
                    capability_rowid INTEGER NOT NULL,
                    lemma_id INTEGER NOT NULL,
                    confidence REAL NOT NULL DEFAULT 1.0,
                    PRIMARY KEY (capability_rowid, lemma_id)
                ) WITHOUT ROWID;
                CREATE INDEX IF NOT EXISTS idx_capability_lemmas_lemma ON capability_lemmas(lemma_id);
                CREATE TABLE IF NOT EXISTS fragment_embedding_status (
                    fragment_id TEXT PRIMARY KEY,
                    input_hash TEXT NOT NULL,
                    embedder TEXT NOT NULL DEFAULT '',
                    status TEXT NOT NULL,
                    reason TEXT NOT NULL DEFAULT '',
                    updated_at INTEGER NOT NULL DEFAULT 0);
                CREATE TABLE IF NOT EXISTS answer_cache (
                    manifest_hash TEXT PRIMARY KEY,
                    answer TEXT NOT NULL,
                    claims_json TEXT NOT NULL DEFAULT '[]',
                    citations_json TEXT NOT NULL DEFAULT '[]',
                    support TEXT NOT NULL DEFAULT '',
                    model TEXT NOT NULL DEFAULT '',
                    prompt_version INTEGER NOT NULL DEFAULT 0,
                    generation TEXT NOT NULL DEFAULT '',
                    created_at INTEGER NOT NULL DEFAULT 0);",
            )
            .map_err(DbError::from)?;
            ensure_file_status_columns(conn)?;
            ensure_answer_cache_generation(conn)?;
            ensure_fragment_q8_column(conn).map_err(DbError::from)?;
            ensure_embedding_status_reason_column(conn)?;
            ensure_fts_doc_column(conn).map_err(DbError::from)?;
            ensure_capabilities_schema7(conn)?;
            ensure_fts_triggers(conn).map_err(DbError::from)?;
            ensure_lemma_dictionary(conn).map_err(DbError::from)?;
            Ok(())
        })?;
    Ok(())
}

/// Add the answer-cache generation column to older databases.
fn ensure_answer_cache_generation(conn: &rusqlite::Connection) -> Result<(), DbError> {
    fluent_db::migrate::ensure_column(
        conn,
        "answer_cache",
        "generation",
        "TEXT NOT NULL DEFAULT ''",
    )
}

/// Add P2 file-status columns to pre-P2 databases (fresh tables already
/// carry them via the idempotent ensure-column no-op guarded here).
fn ensure_file_status_columns(conn: &rusqlite::Connection) -> Result<(), DbError> {
    use fluent_db::migrate::ensure_column;
    for (column, col_def) in [
        ("content_hash", "TEXT"),
        ("index_status", "TEXT DEFAULT 'indexed'"),
        ("fail_count", "INTEGER NOT NULL DEFAULT 0"),
        ("last_error", "TEXT"),
        ("indexed_time", "INTEGER"),
    ] {
        ensure_column(conn, "files", column, col_def)?;
    }
    Ok(())
}

/// FTS column set: `doc` joined the index so comment-only terms stay
/// lexically reachable. FTS5 tables cannot be altered, so databases
/// whose committed DDL differs (missing `doc`, or carrying the
/// reverted `signature`/`heading` columns) rebuild the index from
/// the content table on open. Current databases pay one
/// sqlite_master read and nothing else.
fn ensure_fts_doc_column(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    let sql: String = conn.query_row(
        "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'fragments_fts'",
        [],
        |row| row.get(0),
    )?;
    let fold = sql.to_lowercase();
    let has_four = ["content_text", "symbol_name", "doc", "cjk_text"]
        .iter()
        .all(|column| fold.contains(column));
    let has_reverted = fold.contains("signature") || fold.contains("heading");
    if has_four && !has_reverted {
        return Ok(());
    }
    conn.execute_batch(
        "DROP TABLE IF EXISTS fragments_fts;
         CREATE VIRTUAL TABLE fragments_fts USING fts5(
             content_text, symbol_name, doc, cjk_text,
             tokenize='unicode61 remove_diacritics 2',
             content='fragments', content_rowid='rowid');
         INSERT INTO fragments_fts(fragments_fts) VALUES('rebuild');",
    )
}

/// FTS trigger bodies live here alone: drop-then-create keeps old
/// databases in sync without a second definition site.
///
/// Steady-state opens do zero writes: each trigger is recreated
/// only when its committed definition drifts from the pinned body
/// below (whitespace-insensitive). Unconditional refresh used to
/// bump the schema cookie on every open, invalidating every peer's
/// prepared statements mid-flight — parallel `search` workers died
/// on `vtable constructor failed: fragments_fts` with no write
/// anywhere in the workload. Genuine refreshes (first open after
/// a body change) still run in one immediate transaction so
/// concurrent upgraders serialize instead of interleaving DROP and
/// CREATE.
fn ensure_fts_triggers(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    const TRIGGERS: &[(&str, &str)] = &[
        ("fragments_ai", "CREATE TRIGGER fragments_ai AFTER INSERT ON fragments BEGIN
            INSERT INTO fragments_fts(rowid, content_text, symbol_name, doc, cjk_text)
            VALUES (new.rowid, new.content_text, new.symbol_name, new.doc, new.cjk_text);
        END"),
        ("fragments_ad", "CREATE TRIGGER fragments_ad AFTER DELETE ON fragments BEGIN
            INSERT INTO fragments_fts(fragments_fts, rowid, content_text, symbol_name, doc, cjk_text)
            VALUES ('delete', old.rowid, old.content_text, old.symbol_name, old.doc, old.cjk_text);
        END"),
        ("fragments_au", "CREATE TRIGGER fragments_au AFTER UPDATE ON fragments BEGIN
            INSERT INTO fragments_fts(fragments_fts, rowid, content_text, symbol_name, doc, cjk_text)
            VALUES ('delete', old.rowid, old.content_text, old.symbol_name, old.doc, old.cjk_text);
            INSERT INTO fragments_fts(rowid, content_text, symbol_name, doc, cjk_text)
            VALUES (new.rowid, new.content_text, new.symbol_name, new.doc, new.cjk_text);
        END"),
        ("fragment_summaries_ai", "CREATE TRIGGER fragment_summaries_ai AFTER INSERT ON fragment_summaries BEGIN
            INSERT INTO fragment_summaries_fts(rowid, summary)
            VALUES (new.rowid, new.summary);
        END"),
        ("fragment_summaries_ad", "CREATE TRIGGER fragment_summaries_ad AFTER DELETE ON fragment_summaries BEGIN
            INSERT INTO fragment_summaries_fts(fragment_summaries_fts, rowid, summary)
            VALUES ('delete', old.rowid, old.summary);
        END"),
        ("fragment_summaries_au", "CREATE TRIGGER fragment_summaries_au AFTER UPDATE ON fragment_summaries BEGIN
            INSERT INTO fragment_summaries_fts(fragment_summaries_fts, rowid, summary)
            VALUES ('delete', old.rowid, old.summary);
            INSERT INTO fragment_summaries_fts(rowid, summary)
            VALUES (new.rowid, new.summary);
        END"),
        ("capabilities_ai", "CREATE TRIGGER capabilities_ai AFTER INSERT ON capabilities BEGIN
            INSERT INTO capabilities_fts(rowid, title, purpose, predicate, keywords_json)
            VALUES (new.rowid, new.title, new.purpose, new.predicate, new.keywords_json);
        END"),
        ("capabilities_ad", "CREATE TRIGGER capabilities_ad AFTER DELETE ON capabilities BEGIN
            INSERT INTO capabilities_fts(capabilities_fts, rowid, title, purpose, predicate, keywords_json)
            VALUES ('delete', old.rowid, old.title, old.purpose, old.predicate, old.keywords_json);
        END"),
        ("capabilities_au", "CREATE TRIGGER capabilities_au AFTER UPDATE ON capabilities BEGIN
            INSERT INTO capabilities_fts(capabilities_fts, rowid, title, purpose, predicate, keywords_json)
            VALUES ('delete', old.rowid, old.title, old.purpose, old.predicate, old.keywords_json);
            INSERT INTO capabilities_fts(rowid, title, purpose, predicate, keywords_json)
            VALUES (new.rowid, new.title, new.purpose, new.predicate, new.keywords_json);
        END"),
        ("project_cards_ai", "CREATE TRIGGER project_cards_ai AFTER INSERT ON project_cards BEGIN
            INSERT INTO project_cards_fts(rowid, title, body, aliases_json)
            VALUES (new.rowid, new.title, new.body, new.aliases_json);
        END"),
        ("project_cards_ad", "CREATE TRIGGER project_cards_ad AFTER DELETE ON project_cards BEGIN
            INSERT INTO project_cards_fts(project_cards_fts, rowid, title, body, aliases_json)
            VALUES ('delete', old.rowid, old.title, old.body, old.aliases_json);
        END"),
        ("project_cards_au", "CREATE TRIGGER project_cards_au AFTER UPDATE ON project_cards BEGIN
            INSERT INTO project_cards_fts(project_cards_fts, rowid, title, body, aliases_json)
            VALUES ('delete', old.rowid, old.title, old.body, old.aliases_json);
            INSERT INTO project_cards_fts(rowid, title, body, aliases_json)
            VALUES (new.rowid, new.title, new.body, new.aliases_json);
        END"),
    ];
    fn squashed(sql: &str) -> String {
        sql.split_whitespace().collect::<Vec<_>>().join(" ")
    }
    let mut stale: Vec<(&str, &str)> = Vec::new();
    for (name, desired) in TRIGGERS {
        // Missing or drifted definitions refresh; steady state is
        // read-only, so parallel opens never touch the schema.
        let current: Option<String> = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = ?1",
                rusqlite::params![name],
                |row| row.get::<_, Option<String>>(0),
            )
            .unwrap_or(None);
        if current.as_deref().map(squashed) != Some(squashed(desired)) {
            stale.push((name, desired));
        }
    }
    if stale.is_empty() {
        return Ok(());
    }
    conn.execute_batch("BEGIN IMMEDIATE")?;
    let refreshed = (|| -> rusqlite::Result<()> {
        for (name, desired) in &stale {
            conn.execute_batch(&format!("DROP TRIGGER IF EXISTS {name};"))?;
            conn.execute_batch(desired)?;
        }
        Ok(())
    })();
    match refreshed {
        Ok(()) => conn.execute_batch("COMMIT"),
        Err(error) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(error)
        }
    }
}

/// Schema 7 capability import: new card columns on old databases, and
/// the FTS index rebuilt once to cover title + keywords. FTS5 tables
/// cannot be altered, so old databases rebuild like the doc-column
/// migration above; triggers are refreshed by `ensure_fts_triggers`.
fn ensure_capabilities_schema7(conn: &rusqlite::Connection) -> Result<(), DbError> {
    use fluent_db::migrate::ensure_column;
    for (column, col_def) in [
        ("title", "TEXT NOT NULL DEFAULT ''"),
        ("keywords_json", "TEXT NOT NULL DEFAULT '[]'"),
        ("code_paths_json", "TEXT NOT NULL DEFAULT '[]'"),
        ("symbols_json", "TEXT NOT NULL DEFAULT '[]'"),
        ("origin", "TEXT NOT NULL DEFAULT ''"),
        ("corpus_hash", "TEXT NOT NULL DEFAULT ''"),
    ] {
        ensure_column(conn, "capabilities", column, col_def)?;
    }
    let sql: String = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'capabilities_fts'",
            [],
            |row| row.get(0),
        )
        .map_err(DbError::from)?;
    if sql.contains("title") {
        return Ok(());
    }
    conn.execute_batch(
        "DROP TABLE IF EXISTS capabilities_fts;
         CREATE VIRTUAL TABLE capabilities_fts USING fts5(
             title, purpose, predicate, keywords_json,
             tokenize='unicode61 remove_diacritics 2',
             content='capabilities', content_rowid='rowid');
         INSERT INTO capabilities_fts(capabilities_fts) VALUES('rebuild');",
    )
    .map_err(DbError::from)
}

/// Schema 7 follow-up: every embedding status row carries the reason
/// for its state (`ready` rows keep it empty). Additive column, old
/// databases gain it on open.
fn ensure_embedding_status_reason_column(conn: &rusqlite::Connection) -> Result<(), DbError> {
    fluent_db::migrate::ensure_column(
        conn,
        "fragment_embedding_status",
        "reason",
        "TEXT NOT NULL DEFAULT ''",
    )
}

/// P6 int8 rollout: nullable `embedding_q8` on `fragments` (scale plus
/// dims plus i8 values: `dims + 8` bytes vs `4 * dims` FP32). Guarded like
/// the file status columns — old databases gain the column on open, old
/// FP32 rows keep working through the read fallback.
fn ensure_fragment_q8_column(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    use rusqlite::params;
    let mut existing = std::collections::HashSet::new();
    let mut stmt = conn.prepare("PRAGMA table_info(fragments)")?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
    for name in rows.flatten() {
        existing.insert(name);
    }
    if !existing.contains("embedding_q8") {
        conn.execute(
            "ALTER TABLE fragments ADD COLUMN embedding_q8 BLOB",
            params![],
        )?;
    }
    Ok(())
}

/// Lemma storage normalization: string lemma rows move to integer
/// dictionary keys (`lemma_terms` + integer `fragment_lemmas` rows),
/// preserving lookup order, delete, and rebuild semantics. Old databases
/// migrate on open; the dictionary is derived, so unreferenced terms
/// never block.
fn ensure_lemma_dictionary(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    let columns: Vec<String> = conn
        .prepare("SELECT name FROM pragma_table_info('fragment_lemmas')")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if !columns.iter().any(|name| name == "lemma") {
        return Ok(());
    }
    conn.execute_batch(
        "ALTER TABLE fragment_lemmas RENAME TO fragment_lemmas_legacy;
         CREATE TABLE fragment_lemmas (
             fragment_rowid INTEGER NOT NULL,
             lemma_id INTEGER NOT NULL,
             confidence REAL NOT NULL DEFAULT 1.0,
             PRIMARY KEY (fragment_rowid, lemma_id)
         ) WITHOUT ROWID;
         INSERT OR IGNORE INTO lemma_terms(lemma)
             SELECT DISTINCT lemma FROM fragment_lemmas_legacy;
         INSERT OR IGNORE INTO fragment_lemmas(fragment_rowid, lemma_id, confidence)
             SELECT f.rowid, d.id, l.confidence FROM fragment_lemmas_legacy l
             JOIN fragments f ON f.id = l.fragment_id
             JOIN lemma_terms d ON d.lemma = l.lemma;
         DROP TABLE fragment_lemmas_legacy;
         DROP INDEX IF EXISTS idx_lemmas_lemma;
         CREATE INDEX idx_lemmas_lemma ON fragment_lemmas(lemma_id);",
    )
}
