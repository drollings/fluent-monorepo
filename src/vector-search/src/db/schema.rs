//! Generic node-document schema: DDL and the rename ensure.
//!
//! The shared node document store, a generic embedded-JSON primitive with
//! change-gated sync plus vector/keyword search; any consumer may use it.
//! The guidance P1 fragment schema moved to
//! `guidance_core::query::search_db::schema` (same DDL text). A legacy
//! `guidance_nodes` table renames to `nodes` on open.

use fluent_db::error::DbError;
use fluent_db::store::SqliteStore;

use super::VectorDbError;

/// Generic node-document tables only: the rename ensure, the `nodes`
/// table, the embedding cache, and their indexes. Statement order matches
/// the historical single-batch init so fresh files stay byte-identical.
pub(crate) fn init_generic_schema(store: &SqliteStore) -> Result<(), VectorDbError> {
    // Rename before create: a pre-rename database carries its rows in
    // `guidance_nodes`, and creating `nodes` first would shadow them.
    store.with_conn(|conn| ensure_nodes_table(conn).map_err(DbError::from))?;
    store.init_schema(
        "CREATE TABLE IF NOT EXISTS nodes (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                source TEXT NOT NULL,
                signature TEXT,
                comment TEXT,
                module TEXT NOT NULL,
                language TEXT NOT NULL DEFAULT 'zig',
                embedding BLOB,
                created_at TEXT DEFAULT (datetime('now'))
            );",
    )?;
    store.with_conn(|conn| {
        fluent_db::embedding_cache::init_embedding_cache(conn).map_err(DbError::from)?;
        fluent_db::sqlite::run_batch(
            conn,
            "CREATE INDEX IF NOT EXISTS idx_nodes_name ON nodes(name);
                 CREATE INDEX IF NOT EXISTS idx_nodes_source ON nodes(source);
                 CREATE INDEX IF NOT EXISTS idx_nodes_name_source ON nodes(name, source);
                 CREATE INDEX IF NOT EXISTS idx_cache_query_hash ON embedding_cache(query_hash);",
        )
        .map_err(DbError::from)?;
        Ok(())
    })?;
    Ok(())
}

/// Generic node document store: a legacy `guidance_nodes` table renames
/// to `nodes` on open when a pre-rename database still carries it; fresh
/// databases create `nodes` directly. The store is a shared primitive
/// (embedded JSON documents with change-gated sync plus vector/keyword
/// search), not guidance-specific.
/// Generic `(name, source)` FTS5 sidecar over a node table. Table names are
/// parameters (never interpolated content — both go through `quote_ident`)
/// so the helper stays domain-free: hardcoding Coral's `context_nodes`
/// names here would leak a consumer's schema into the shared crate. The
/// `(name, source)` column shape and `rowid↔id` mapping are fixed because
/// they *are* the shared contract — the generic node-document shape both
/// `vector-search` (`nodes`) and Coral (`context_nodes`) store. Current
/// consumer: Coral's `context_nodes_fts` (`src/coral/src/db/schema.rs`,
/// `src/coral/src/db/nodes.rs`).
pub fn init_name_source_fts(
    store: &SqliteStore,
    fts_table: &str,
    base_table: &str,
) -> Result<(), fluent_db::error::DbError> {
    let fts = fluent_db::sqlite::quote_ident(fts_table)?;
    let base = fluent_db::sqlite::quote_ident(base_table)?;
    store.with_conn(|conn| {
        fluent_db::sqlite::run_batch(
            conn,
            &format!(
                "CREATE VIRTUAL TABLE IF NOT EXISTS {fts} USING fts5(name, source);\n\
                 INSERT INTO {fts}(rowid, name, source)\n\
                 SELECT id, name, source FROM {base}\n\
                 WHERE id NOT IN (SELECT rowid FROM {fts});"
            ),
        )?;
        Ok(())
    })?;
    Ok(())
}

/// Mirror one base row into the FTS index: delete-then-insert per rowid so
/// re-ingestion (`INSERT OR IGNORE`) and re-syncs never duplicate. Callers
/// skip this entirely when the base-table write changed 0 rows (preserves
/// Coral's idempotent-reingest invariant in `src/coral/src/db/nodes.rs`).
pub fn sync_name_source_fts_row(
    conn: &rusqlite::Connection,
    fts_table: &str,
    rowid: i64,
    name: &str,
    source: &str,
) -> Result<(), fluent_db::error::DbError> {
    let fts = fluent_db::sqlite::quote_ident(fts_table)?;
    fluent_db::query::execute(
        conn,
        &format!("DELETE FROM {fts} WHERE rowid = ?1"),
        rusqlite::params![rowid],
    )?;
    fluent_db::query::execute(
        conn,
        &format!("INSERT INTO {fts}(rowid, name, source) VALUES (?1, ?2, ?3)"),
        rusqlite::params![rowid, name, source],
    )?;
    Ok(())
}

fn ensure_nodes_table(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    let mut stmt = conn.prepare(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name IN ('guidance_nodes', 'nodes')",
    )?;
    let tables: Vec<String> = stmt
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    if tables.contains(&"guidance_nodes".to_string()) && !tables.contains(&"nodes".to_string()) {
        conn.execute_batch("ALTER TABLE guidance_nodes RENAME TO nodes")?;
    }
    Ok(())
}
