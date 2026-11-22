//! SQLite connection setup, WAL mode, schema init, and HNSW construction —
//! the canonical home of the workspace's *raw* SQLite helpers.
//!
//! All items are gated on the `sqlite` Cargo feature. The `embedding_cache`
//! table DDL is intentionally absent: it is LLM caching policy owned by
//! `fluent_db::embedding_cache`, not generic connection mechanics.

use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, Result};

use crate::error::DbError;

/// Quote `id` as a SQL identifier, rejecting anything that could break out
/// of the quoted token: empty strings, NUL bytes, embedded `"` (terminates
/// the quote), and `;` (statement separator). Everything else is wrapped in
/// double quotes — the check is a reject list rather than an allowlist, so
/// legitimate future non-ASCII identifiers pass.
pub fn quote_ident(id: &str) -> Result<String, DbError> {
    if id.is_empty() || id.contains(['"', ';', '\0']) {
        return Err(DbError::InvalidIdentifier(format!(
            "identifier must be non-empty and free of quotes, semicolons, and NUL bytes: {id:?}"
        )));
    }
    Ok(format!("\"{id}\""))
}

/// Open a connection to `path` with WAL journal mode and a busy timeout.
///
/// `PRAGMA journal_mode=WAL` allows concurrent readers while one writer holds
/// the lock. `PRAGMA busy_timeout=5000` prevents `SQLITE_BUSY` from racing
/// the Tokio blocking pool.
pub fn open_wal(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path)?;
    conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000;")?;
    Ok(conn)
}

/// Open an in-memory connection with WAL mode enabled.
///
/// WAL mode on an in-memory database is a no-op, but we keep it so callers
/// don't need to branch on whether the connection is file-backed.
pub fn open_in_memory() -> Result<Connection> {
    let conn = Connection::open_in_memory()?;
    conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000;")?;
    Ok(conn)
}

/// Open a connection to a **named shared-cache in-memory** database.
///
/// Every connection opened with the same `name` participates in one shared
/// in-memory database, so a pool of connections to `memdb{N}` sees the same
/// tables and data. This is the fix for the pool-isolation bug where each
/// checkout silently saw a different private empty DB: `open_in_memory()`
/// (and SQLite's bare `:memory:`) create a *per-connection* database, which is
/// incoherent under concurrent pooling.
///
/// The database lives exactly as long as at least one connection to it stays
/// open and is destroyed when the last connection closes — callers must keep a
/// connection (the pool's idle set does) alive for the DB's lifetime.
///
/// `PRAGMA busy_timeout=5000` prevents `SQLITE_BUSY` from racing the Tokio
/// blocking pool. `journal_mode=WAL` is deliberately **not** set: WAL is
/// unsupported on shared-cache memory databases and errors; the default
/// (memory) journal is correct here.
pub fn open_shared_in_memory(name: &str) -> Result<Connection> {
    let conn = Connection::open_with_flags(
        format!("file:{name}?mode=memory&cache=shared"),
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_URI,
    )?;
    conn.busy_timeout(Duration::from_secs(5))?;
    Ok(conn)
}

/// Execute a multi-statement SQL batch (e.g. DDL) on `conn`.
pub fn run_batch(conn: &Connection, schema: &str) -> Result<()> {
    conn.execute_batch(schema)
}

/// True when `e` is a SQLite `UNIQUE` or `PRIMARY KEY` constraint violation.
///
/// Generalizes coral's `db/mod.rs` classifier so any consumer can surface a
/// duplicate-key error as a typed variant instead of a raw `SqliteError`.
/// Extended codes: 2067 = `SQLITE_CONSTRAINT_UNIQUE`, 1555 =
/// `SQLITE_CONSTRAINT_PRIMARYKEY`.
pub fn is_unique_violation(e: &rusqlite::Error) -> bool {
    matches!(
        e,
        rusqlite::Error::SqliteFailure(ffi, _)
            if ffi.code == rusqlite::ErrorCode::ConstraintViolation
                && (ffi.extended_code == 2067 || ffi.extended_code == 1555)
    )
}

/// Build the `?,?,?,…` placeholder list for a parameterized `WHERE x IN (...)`.
///
/// Returns a comma-separated `?` placeholder list for an `IN (...)` clause.
///
/// For `n == 0` this returns an empty string — callers must guard, since
/// `IN ()` is invalid SQL. New code with dynamic arity must use
/// [`in_clause_or_null`], which stays valid SQL for `n == 0`.
///
/// Deprecated for dynamic arity: prefer [`in_clause_or_null`] in all new
/// code and migrations of guarded callers. `in_clause` stays only for the
/// chunked-fetch hot path where emptiness is filtered before formatting
/// (`db/src/query.rs`).
#[deprecated(
    since = "0.1.0",
    note = "use `in_clause_or_null` for dynamic arity; `in_clause(0)` is invalid SQL"
)]
/// Build the `?,?,?,…` placeholder list for a parameterized `WHERE x IN (...)`.
///
/// Returns a comma-separated `?` placeholder list for an `IN (...)` clause.
///
/// For `n == 0` this returns an empty string — callers must guard, since
/// `IN ()` is invalid SQL. New code with dynamic arity must use
/// [`in_clause_or_null`], which stays valid SQL for `n == 0`.
///
/// Deprecated for dynamic arity: prefer [`in_clause_or_null`] in all new
/// code and migrations of guarded callers. `in_clause` stays only for the
/// chunked-fetch hot path where emptiness is filtered before formatting
/// (`db/src/query.rs`).
pub fn in_clause(n: usize) -> String {
    "?,".repeat(n).trim_end_matches(',').to_string()
}

/// Placeholder list that stays valid SQL for `n == 0`: `IN (NULL)` matches
/// no rows instead of failing to prepare like `IN ()` does.
///
/// This is the documented constructor for dynamic arity: prefer it in all
/// new code and in migrations of guarded callers. `in_clause` stays only
/// for the chunked-fetch hot path where emptiness is filtered before
/// formatting.
#[must_use]
pub fn in_clause_or_null(n: usize) -> String {
    if n == 0 {
        return "NULL".to_string();
    }
    #[allow(deprecated)]
    in_clause(n)
}

#[cfg(test)]
#[path = "../tests/sqlite.rs"]
mod sqlite_tests;
