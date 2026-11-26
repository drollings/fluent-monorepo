//! Exact-default vector store: fragment vectors in SQLite, cosine
//! scan merged over committed rows plus a staged memtable, every hit
//! verified by content hash. The ANN graph arm is unbought (no
//! bottleneck at this scale), so the adaptive dispatcher pins Exact
//! at every scale — the graph arrives only with a profiled
//! bottleneck, battery parity, and a calibrated drain cadence.

use std::collections::BTreeMap;
use std::fmt::Write as _;

/// One stored vector: identity plus the hash its recall verifies.
#[derive(Debug, Clone)]
pub struct StoredVector {
    /// Fragment id (`path + name + start`, content-stable).
    pub id: String,
    /// Owning file (filter pushdown without a join).
    pub file_path: String,
    /// Unit-scale embedding values.
    pub values: Vec<f32>,
    /// Blake3 of the fragment content at store time.
    pub content_hash: String,
}

/// One exact-recall hit: identity plus cosine score.
#[derive(Debug, Clone)]
pub struct VectorHit {
    /// Fragment id.
    pub id: String,
    /// Owning file.
    pub path: String,
    /// Symbol name.
    pub name: String,
    /// Cosine similarity (higher is better).
    pub score: f32,
}

/// Vector-store failure: storage faults plus loud shape faults.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum VectorError {
    /// SQLite fault.
    #[error("sqlite fault: {0}")]
    Db(String),
    /// Query/store dims differ in the single-dims domain.
    #[error("dims mismatch: store holds {expected}, got {got}")]
    DimsMismatch {
        /// Committed dimensionality.
        expected: usize,
        /// Offered dimensionality.
        got: usize,
    },
    /// Zero-length vectors carry no direction.
    #[error("empty vector for {0}")]
    EmptyVector(String),
}

impl From<rusqlite::Error> for VectorError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Db(error.to_string())
    }
}

/// Dispatch verdict, reused from the shared adaptive policy: the
/// graph arm is unbought, so with no built graph every scale and
/// filter shape resolves `BruteForce`. The bar that would let a built
/// graph serve is unchanged from the shared shape (profiled
/// bottleneck, no drift, above threshold) — this corpus meets none
/// of its serving conditions.
pub use search_vector::hnsw::Dispatch;

/// Adaptive dispatcher, composing the shared policy: narrow filters
/// take the exact path at the call site (same rule as the shared
/// callers), everything else asks the policy with no built graph —
/// which resolves `BruteForce` by construction. No second vocabulary.
#[must_use]
pub fn dispatch(rows: usize, filtered: bool) -> Dispatch {
    use search_vector::hnsw::{AdaptiveHnsw, Dispatch as Shared};
    if filtered {
        return Shared::BruteForce;
    }
    AdaptiveHnsw::for_fragments().dispatch_detailed(false, rows, false)
}

/// One staged row: the uncommitted half of the exact scan.
#[derive(Debug, Clone)]
struct StagedRow {
    file_path: String,
    values: Vec<f32>,
    content_hash: String,
}

/// Process-local staging tier: append-or-update by id, retire when
/// the committed hash catches up, drain atomically into SQL.
/// Never persisted, never shared across corpora.
#[derive(Debug, Clone, Default)]
pub struct Memtable {
    rows: BTreeMap<String, StagedRow>,
}

impl Memtable {
    /// Stage one vector, updating in place on id collision.
    pub fn stage(&mut self, id: String, file_path: String, values: Vec<f32>, content_hash: String) {
        self.rows.insert(
            id,
            StagedRow {
                file_path,
                values,
                content_hash,
            },
        );
    }

    /// Staged row count.
    #[must_use]
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// True when empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Drop the staged row when its hash already matches committed
    /// state (drained or never dirty). Returns true while the row
    /// stays staged (hash drift); false once retired or unknown.
    pub fn retire_if_unchanged(&mut self, id: &str, committed_hash: &str) -> bool {
        match self.rows.get(id) {
            Some(row) if row.content_hash == committed_hash => {
                self.rows.remove(id);
                false
            }
            Some(_) => true,
            None => false,
        }
    }

    /// Commit every staged row in one transaction, then clear.
    /// Uniform dims enforced by the store below.
    pub fn drain(&mut self, conn: &rusqlite::Connection) -> Result<usize, VectorError> {
        if self.rows.is_empty() {
            return Ok(0);
        }
        let rows: Vec<StoredVector> = self
            .rows
            .iter()
            .map(|(id, row)| StoredVector {
                id: id.clone(),
                file_path: row.file_path.clone(),
                values: row.values.clone(),
                content_hash: row.content_hash.clone(),
            })
            .collect();
        let count = store_vectors(conn, &rows)?;
        self.rows.clear();
        Ok(count)
    }
}

fn ensure_schema(conn: &rusqlite::Connection) -> Result<(), VectorError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS fragment_vectors(
           id TEXT PRIMARY KEY,
           file_path TEXT NOT NULL,
           dims INTEGER NOT NULL,
           vector BLOB NOT NULL,
           content_hash TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_vec_file ON fragment_vectors(file_path);",
    )?;
    Ok(())
}

fn encode(values: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(4 * values.len());
    for value in values {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes
}

fn decode(bytes: &[u8]) -> Option<Vec<f32>> {
    if bytes.len() % 4 != 0 {
        return None;
    }
    Some(
        bytes
            .chunks_exact(4)
            .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
            .collect(),
    )
}

/// Upsert vectors with their content hashes in one transaction.
/// Single-dims domain: every row must match the first row's length.
pub fn store_vectors(
    conn: &rusqlite::Connection,
    rows: &[StoredVector],
) -> Result<usize, VectorError> {
    ensure_schema(conn)?;
    let Some(first) = rows.first() else {
        return Ok(0);
    };
    if first.values.is_empty() {
        return Err(VectorError::EmptyVector(first.id.clone()));
    }
    let dims = first.values.len();
    for row in rows {
        if row.values.len() != dims {
            return Err(VectorError::DimsMismatch {
                expected: dims,
                got: row.values.len(),
            });
        }
        if row.values.is_empty() {
            return Err(VectorError::EmptyVector(row.id.clone()));
        }
    }
    let tx = conn.unchecked_transaction()?;
    {
        let mut insert = tx.prepare_cached(
            "INSERT OR REPLACE INTO fragment_vectors
             (id, file_path, dims, vector, content_hash)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        for row in rows {
            insert.execute(rusqlite::params![
                row.id,
                row.file_path,
                dims as i64,
                encode(&row.values),
                row.content_hash,
            ])?;
        }
    }
    tx.commit()?;
    Ok(rows.len())
}

/// Backfill every fragment through `embed`, staged then drained in
/// one commit. Explicit offline step only: no model runs in the sync
/// path (the M6 bulk budget has no room for embedding), so the
/// production provider plugs here at serving time, never by default.
pub fn backfill(
    conn: &rusqlite::Connection,
    embed: impl Fn(&str) -> Vec<f32>,
) -> Result<usize, VectorError> {
    ensure_schema(conn)?;
    let mut statement =
        conn.prepare("SELECT f.id, f.file_path, f.content_text FROM fragments f ORDER BY f.id")?;
    let fragments: Vec<(String, String, String)> = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut staged = Memtable::default();
    for (id, file_path, content) in &fragments {
        let values = embed(content);
        if values.is_empty() {
            return Err(VectorError::EmptyVector(id.clone()));
        }
        staged.stage(
            id.clone(),
            file_path.clone(),
            values,
            common_core::hash::blake3_hex(content.as_bytes()),
        );
    }
    staged.drain(conn)
}

fn table_dims(conn: &rusqlite::Connection) -> Result<Option<usize>, VectorError> {
    let exists: Option<String> = conn
        .query_row(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'fragment_vectors'",
            [],
            |row| row.get(0),
        )
        .ok();
    if exists.is_none() {
        return Ok(None);
    }
    let dims: Option<i64> =
        conn.query_row("SELECT MAX(dims) FROM fragment_vectors", [], |row| {
            row.get(0)
        })?;
    Ok(dims.map(|dims| dims as usize))
}

/// SQLite bind-variable ceiling guard: no single statement may
/// carry more bind variables than every supported build allows
/// (the historical floor is 999). Verification pages through
/// candidate ids instead of assuming a large limit — the 100k
/// hard failure dies here, not in a bigger store.
const VERIFY_PAGE_VARS: usize = 999;

/// Verify-by-hash lookup, paged: one `IN` query per page, merged
/// into one id-keyed map. Paging is content-neutral (same rows,
/// same map) — the page width only bounds statement size.
pub(crate) fn lookup_live(
    conn: &rusqlite::Connection,
    ids: &[String],
    page_vars: usize,
) -> Result<BTreeMap<String, (String, String, String)>, VectorError> {
    let mut live: BTreeMap<String, (String, String, String)> = BTreeMap::new();
    for page in ids.chunks(page_vars.max(1)) {
        let placeholders: Vec<String> = (0..page.len())
            .map(|index| format!("?{}", index + 1))
            .collect();
        let lookup = format!(
            "SELECT id, file_path, symbol_name, content_text FROM fragments WHERE id IN ({})",
            placeholders.join(",")
        );
        let mut statement = conn.prepare(&lookup)?;
        let rows: Vec<(String, String, String, String)> = statement
            .query_map(
                rusqlite::params_from_iter(
                    page.iter()
                        .map(|id| rusqlite::types::Value::Text(id.clone())),
                ),
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?
            .collect::<Result<Vec<(String, String, String, String)>, _>>()?;
        for (id, file_path, name, content) in rows {
            live.insert(id, (file_path, name, content));
        }
    }
    Ok(live)
}

/// Exact cosine recall over committed rows merged with staged rows,
/// every candidate verified by content hash against live fragments.
/// Orphaned ids (purged fragments) and hash drift both drop silently
/// per row — never a wrong hit, and purged data never resurfaces.
/// Deterministic order: score descending, fragment id ascending.
pub fn search_exact(
    conn: &rusqlite::Connection,
    staged: &Memtable,
    query: &[f32],
    limit: usize,
    filter: &super::index::SearchFilter,
) -> Result<Vec<VectorHit>, VectorError> {
    if query.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let committed = table_dims(conn)?;
    let expected = match committed {
        Some(dims) => dims,
        None if staged.is_empty() => return Ok(Vec::new()),
        None => staged
            .rows
            .values()
            .next()
            .map_or(query.len(), |row| row.values.len()),
    };
    if query.len() != expected {
        return Err(VectorError::DimsMismatch {
            expected,
            got: query.len(),
        });
    }
    let mut candidates: BTreeMap<String, (String, Vec<f32>, String)> = BTreeMap::new();
    if committed.is_some() {
        let mut sql =
            String::from("SELECT id, file_path, vector, content_hash FROM fragment_vectors");
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(paths) = &filter.paths {
            if paths.is_empty() {
                sql.push_str(" WHERE 1 = 0");
            } else {
                let placeholders: Vec<String> = (0..paths.len())
                    .map(|index| format!("?{}", index + 1))
                    .collect();
                let _ = write!(sql, " WHERE file_path IN ({})", placeholders.join(","));
                values.extend(
                    paths
                        .iter()
                        .map(|path| rusqlite::types::Value::Text(path.clone())),
                );
            }
        }
        let mut statement = conn.prepare(&sql)?;
        let rows = statement.query_map(rusqlite::params_from_iter(values), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Vec<u8>>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?;
        for row in rows {
            let (id, file_path, blob, hash) = row?;
            if let Some(decoded) = decode(&blob) {
                if decoded.len() == expected {
                    candidates.insert(id, (file_path, decoded, hash));
                }
            }
        }
    }
    for (id, row) in &staged.rows {
        if row.values.len() != expected {
            continue;
        }
        let keep = match &filter.paths {
            None => true,
            Some(paths) => paths.iter().any(|path| path == &row.file_path),
        };
        if keep {
            candidates.insert(
                id.clone(),
                (
                    row.file_path.clone(),
                    row.values.clone(),
                    row.content_hash.clone(),
                ),
            );
        }
    }
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<String> = candidates.keys().cloned().collect();
    let live = lookup_live(conn, &ids, VERIFY_PAGE_VARS)?;
    let mut verified: Vec<(String, Vec<f32>)> = Vec::new();
    let mut meta: BTreeMap<String, (String, String)> = BTreeMap::new();
    for (id, (_, values, claimed)) in &candidates {
        let Some((file_path, name, content)) = live.get(id) else {
            continue;
        };
        if common_core::hash::blake3_hex(content.as_bytes()) != *claimed {
            continue;
        }
        meta.insert(id.clone(), (file_path.clone(), name.clone()));
        verified.push((id.clone(), values.clone()));
    }
    // Top-K and distance mapping compose the shared seams: one cosine
    // kernel, one truncation, one presentation mapping — never local
    // copies. Candidates arrive id-ordered and the shared sort is
    // stable, so ties keep the deterministic id order.
    let ranked = search_vector::math::knn_brute_force(
        query,
        verified
            .iter()
            .map(|(id, values)| (id.clone(), values.as_slice())),
        limit,
    );
    let hits =
        search_vector::math::scored_hits(ranked, search_vector::math::distance_to_similarity)
            .into_iter()
            .map(|(id, score)| {
                let (path, name) = meta.get(&id).cloned().unwrap_or_default();
                VectorHit {
                    id,
                    path,
                    name,
                    score,
                }
            })
            .collect();
    Ok(hits)
}
