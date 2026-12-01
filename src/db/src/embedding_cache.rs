//! Embedding-cache DDL + row ops — the single owner.
//!
//! Generic SQLite schema with no LLM logic (one table keyed by
//! `UNIQUE(query_hash)`), so it lives with the other DDL in `fluent-db`
//! rather than in a client crate. Previously homed in `fluent-llm`; the
//! former re-export shim is gone — consumers use this path directly (the
//! fluent-llm no-domain-imports guard forbids `use fluent_db` in client
//! crates).
//!
//! `UNIQUE(query_hash)` is identity, not quality — cached-embedding reuse
//! is key-equality, never similarity.
//!
//! Row ops are plain `(key, text, blob)` — no embedding types, no vector
//! math. Embedding-aware keying (`EmbeddingContentKey`) and float encoding
//! live in `vector-search`; this module only stores opaque bytes.

use rusqlite::{Connection, Result};

/// Canonical `embedding_cache` table DDL.
pub const EMBEDDING_CACHE_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS embedding_cache (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    query_hash TEXT NOT NULL UNIQUE,
    query_text TEXT NOT NULL,
    embedding BLOB NOT NULL,
    created_at TEXT DEFAULT (datetime('now'))
)";

/// Create the `embedding_cache` table if it doesn't already exist.
pub fn init_embedding_cache(conn: &Connection) -> Result<()> {
    conn.execute_batch(EMBEDDING_CACHE_SCHEMA)
}

/// Read one cached blob by key. `None` on miss — never an error for a
/// missing row (callers treat absence as recompute, not failure).
pub fn read_embedding(conn: &Connection, key: &str) -> Option<Vec<u8>> {
    let mut stmt = conn
        .prepare("SELECT embedding FROM embedding_cache WHERE query_hash = ?1")
        .ok()?;
    let bytes: Result<Vec<u8>, _> = stmt.query_row([key], |row| row.get(0));
    bytes.ok()
}

/// Upsert one cached blob. Overwrites on key collision; caller owns keying.
pub fn write_embedding(conn: &Connection, key: &str, text: &str, blob: &[u8]) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO embedding_cache (query_hash, query_text, embedding) VALUES (?1, ?2, ?3)",
        rusqlite::params![key, text, blob],
    )?;
    Ok(())
}

#[cfg(test)]
#[path = "../tests/embedding_cache.rs"]
mod tests;
