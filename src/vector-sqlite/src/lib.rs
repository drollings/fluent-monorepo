//! SQLite vector-search backend behind the [`vector_seam::VectorSearch`] seam.
//!
//! One table (`vectors`: `id INTEGER PRIMARY KEY`, `embedding BLOB NOT NULL`
//! as little-endian `f32`s) plus brute-force cosine scan at query time.
//! SQLite is the source of truth; there is no second index to drift.
//!
//! Failure posture (seam contract): construction can fail (`open`
//! returns `Result`); `insert` is best-effort and `search` degrades to
//! empty on store failure — corrupt rows and dimension mismatches are
//! skipped, never served, never panicked on.

#![forbid(unsafe_code)]

use fluent_db::error::DbError;
use fluent_db::store::SqliteStore;
use rusqlite::params;

/// SQLite-backed [`vector_seam::VectorSearch`]: cosine scan over LE-`f32`
/// blobs. `Send + Sync` via the store's interior lock; no embedder, no
/// runtime, no tantivy, no HNSW.
pub struct SqliteVectorStore {
    store: SqliteStore,
}

/// Failures opening or initializing the store (construction only — recall
/// itself never errors, per the seam contract).
#[derive(Debug, thiserror::Error)]
pub enum SqliteVectorError {
    /// The store could not be opened or the schema created.
    #[error("sqlite vector store: {0}")]
    Db(#[from] DbError),
}

impl SqliteVectorStore {
    /// Canonical `vectors` table DDL.
    pub const SCHEMA: &'static str = "CREATE TABLE IF NOT EXISTS vectors (
        id INTEGER PRIMARY KEY,
        embedding BLOB NOT NULL
    )";

    fn init(store: &SqliteStore) -> Result<(), DbError> {
        store.init_schema(Self::SCHEMA)
    }

    /// Open (creating) the file-backed store.
    pub fn open(path: &std::path::Path) -> Result<Self, SqliteVectorError> {
        let store = SqliteStore::open(path)?;
        Self::init(&store)?;
        Ok(Self { store })
    }

    /// Hermetic store (no filesystem).
    pub fn open_in_memory() -> Result<Self, SqliteVectorError> {
        let store = SqliteStore::open_in_memory()?;
        Self::init(&store)?;
        Ok(Self { store })
    }

    /// Little-endian `f32` codec (storage only — never a math kernel).
    fn encode(vec: &[f32]) -> Vec<u8> {
        vec.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    /// Decode, returning `None` for corrupt rows (length `% 4 != 0`).
    fn decode(blob: &[u8]) -> Option<Vec<f32>> {
        if blob.is_empty() || blob.len() % 4 != 0 {
            return None;
        }
        Some(
            blob.chunks_exact(4)
                .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect(),
        )
    }
}

impl vector_seam::VectorSearch for SqliteVectorStore {
    fn insert(&self, id: i64, embedding: &[f32]) {
        if embedding.is_empty() {
            return;
        }
        let blob = Self::encode(embedding);
        let _ = self.store.with_conn(|conn| {
            fluent_db::query::execute(
                conn,
                "INSERT OR REPLACE INTO vectors (id, embedding) VALUES (?1, ?2)",
                params![id, blob],
            )?;
            Ok::<_, DbError>(())
        });
    }

    fn search(&self, query: &[f32], k: usize) -> Vec<(i64, f32)> {
        if query.is_empty() || k == 0 {
            return Vec::new();
        }
        let rows: Vec<(i64, Vec<u8>)> = self
            .store
            .query_rows("SELECT id, embedding FROM vectors", &[], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
            })
            .unwrap_or_default();
        let scored: Vec<(i64, f32)> = rows
            .into_iter()
            .filter_map(|(id, blob)| {
                let vec = Self::decode(&blob)?;
                if vec.len() != query.len() {
                    return None;
                }
                Some((id, vector_math::cosine_similarity_f32(query, &vec)))
            })
            .collect();
        common_core::score::top_k_by_score(scored, k, |(_, sim)| *sim, true)
    }

    fn len(&self) -> usize {
        self.store
            .query_row("SELECT COUNT(*) FROM vectors", &[], |row| {
                row.get::<_, i64>(0)
            })
            .ok()
            .flatten()
            .unwrap_or(0)
            .max(0) as usize
    }
}

#[cfg(test)]
#[path = "../tests/vector_conformance.rs"]
mod vector_conformance_tests;

#[cfg(test)]
#[path = "../tests/weight.rs"]
mod weight_tests;
