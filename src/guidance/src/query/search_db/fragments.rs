//! Fragment recall rows, filter pushdown, and FTS match building.
//!
//! Moved verbatim from `search-vector`: `FileRecord`/`Fragment*` row
//! shapes, `NodeSyncFingerprint`, `FragmentFilter` + `append_fragment_filter`,
//! and `build_fts_match`. Row `from_row` constructors and the filter helper
//! are crate-visible for the `GuidanceSearchDb` queries in `search_db`; everything
//! else keeps its exact prior visibility. No SQL text changed.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use fluent_db::error::DbError;
use rusqlite::params;
use search_vector::math as vector;

use super::VectorDbError;

// -- P1 fragment records, filter, and FTS match builder ---------------------

/// Indexed file row (mirrors the P0 `FileInfo` contract).
#[derive(Debug, Clone, PartialEq, Eq)]
/// -- P1 fragment records, filter, and FTS match builder ---------------------
/// Indexed file row (mirrors the P0 `FileInfo` contract).
pub struct FileRecord {
    /// Stable file id.
    pub id: String,
    /// Absolute workspace path.
    pub absolute_path: String,
    /// Workspace-relative path.
    pub relative_path: String,
    /// Owning root path.
    pub root_path: String,
    /// File size in bytes.
    pub size_bytes: u64,
    /// Last-modified time (ms epoch).
    pub last_modified_time: i64,
    /// File kind tag.
    pub kind: Option<String>,
    /// Format tag.
    pub format: String,
    /// Content hash (sha256 hex), when computed.
    pub content_hash: Option<String>,
    /// Index status (`indexed` | `failed` | `None` = pending).
    pub index_status: Option<String>,
    /// Consecutive failure count.
    pub fail_count: i64,
    /// Last failure reason.
    pub last_error: Option<String>,
}

impl FileRecord {
    pub(crate) fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            absolute_path: row.get(1)?,
            relative_path: row.get(2)?,
            root_path: row.get(3)?,
            size_bytes: row.get::<_, i64>(4)? as u64,
            last_modified_time: row.get(5)?,
            kind: row.get(6)?,
            format: row.get(7)?,
            content_hash: row.get(8)?,
            index_status: row.get(9)?,
            fail_count: row.get(10)?,
            last_error: row.get(11)?,
        })
    }
}

/// Freshness fingerprint of a file's committed fragment row (see
/// `GuidanceSearchDb::fragment_freshness`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FragmentFreshness {
    /// File size in bytes at ingest time.
    pub size_bytes: u64,
    /// Last-modified time (ms epoch) at ingest time.
    pub last_modified_time: i64,
    /// Whether any committed fragment carries an embedding.
    pub embedded: bool,
}

/// Change fingerprint for the node-sync gate (see
/// [`GuidanceDb::sync_from_dir`]): the doc set is unchanged iff both
/// the file count and the newest mtime match the last successful sync.
/// The mtime is carried at nanosecond resolution — a millisecond stamp
/// cannot separate two same-length rewrites that land inside one
/// millisecond, so a doc edited that way would read as unchanged and be
/// skipped. Same risk class as all mtime discipline here: a delete+add
/// pair that keeps the count with an older-or-equal max mtime reads as
/// fresh (change detection, not content addressing).
///
/// `gen` is the disposable-index marker: a hash over the sidecar header
/// manifest (one first line per file, so the gate never pays for bodies)
/// that refuses a mismatched index and rebuilds. Headerless legacy files
/// contribute path, mtime, and size instead, documented as content-blind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NodeSyncFingerprint {
    /// Newest member-doc mtime (ns epoch), 0 when unreadable.
    pub(crate) max_mtime_ns: i64,
    /// Member-doc file count.
    pub(crate) file_count: usize,
    /// GEN manifest hash over the sidecar headers.
    pub(crate) gen_hash: String,
}

/// First line of a file without parsing it: the GEN manifest reads
/// headers only, never bodies.
fn first_line_raw(path: &std::path::Path) -> Option<String> {
    use std::io::BufRead as _;
    let file = std::fs::File::open(path).ok()?;
    std::io::BufReader::new(file).lines().next()?.ok()
}

pub(crate) fn node_sync_fingerprint(json_files: &[std::path::PathBuf]) -> NodeSyncFingerprint {
    let mut max_mtime_ns = 0i64;
    let mut manifest = String::new();
    let mut sorted: Vec<&std::path::PathBuf> = json_files.iter().collect();
    sorted.sort();
    for path in sorted {
        let ns = common_core::io::mtime(path).map_or(0, common_core::io::system_time_ns);
        max_mtime_ns = max_mtime_ns.max(ns.min(i64::MAX as u64) as i64);
        manifest.push_str(&path.to_string_lossy());
        manifest.push('\0');
        if let Some(line) = first_line_raw(path) {
            manifest.push_str(&line);
        } else {
            let size = std::fs::metadata(path).map_or(0, |m| m.len());
            let _ = write!(manifest, "{ns}:{size}");
        }
        manifest.push('\n');
    }
    NodeSyncFingerprint {
        max_mtime_ns,
        file_count: json_files.len(),
        gen_hash: common_core::hash::blake3_hex(manifest.as_bytes()),
    }
}

/// Fragment row for ingestion (mirrors the P0 `EntityFragment` contract;
/// `cjk_text` is the space-joined bigram expansion computed by the
/// guidance-core ingestion helper).
#[derive(Debug, Clone, PartialEq)]
pub struct FragmentRecord {
    /// Fragment id (unique per file).
    pub id: String,
    /// Group id; the major carries its own id.
    pub group: Option<String>,
    /// Owning file id.
    pub file_id: String,
    /// Serialized range.
    pub range_json: String,
    /// Content kind (`text` | `image`).
    pub content_kind: String,
    /// Text content, if any.
    pub content_text: Option<String>,
    /// Space-joined CJK bigram expansion.
    pub cjk_text: String,
    /// Symbol type / name / scope / signature / doc / modifiers.
    pub symbol_type: Option<String>,
    /// Symbol type / name / scope / signature / doc / modifiers.
    pub symbol_name: Option<String>,
    /// Symbol type / name / scope / signature / doc / modifiers.
    pub scope: Option<String>,
    /// Symbol type / name / scope / signature / doc / modifiers.
    pub signature: Option<String>,
    /// Symbol type / name / scope / signature / doc / modifiers.
    pub doc: Option<String>,
    /// Symbol type / name / scope / signature / doc / modifiers.
    pub modifiers: String,
    /// Markdown heading, if any.
    pub heading: Option<String>,
    /// Heading level, if any.
    pub heading_level: Option<i64>,
    /// Fragment embedding, if any.
    pub embedding: Option<Vec<f32>>,
}

/// Lemma row for the `fragment_lemmas` L2 table.
#[derive(Debug, Clone, PartialEq)]
pub struct FragmentLemma {
    /// Owning fragment id.
    pub fragment_id: String,
    /// Lemma string.
    pub lemma: String,
    /// Parse confidence.
    pub confidence: f64,
}

/// Identity row for one definition: the content-stable symbol key
/// plus the interface fingerprint that separates interface edits
/// from body edits. One row per (file, symbol, scope); window
/// chunks of one entity share the row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolRecord {
    /// Stable symbol id (`file#scope::name`, no positional index).
    pub symbol_id: String,
    /// Owning file id.
    pub file_id: String,
    /// Declared name, if any.
    pub name: Option<String>,
    /// Lexical scope breadcrumb.
    pub scope: Option<String>,
    /// Hash of the interface (name, type, scope, signature).
    pub interface_hash: String,
}

impl SymbolRecord {
    pub(crate) fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            symbol_id: row.get(0)?,
            file_id: row.get(1)?,
            name: row.get(2)?,
            scope: row.get(3)?,
            interface_hash: row.get(4)?,
        })
    }
}

/// Full fragment row for hit materialization.
#[derive(Debug, Clone, PartialEq)]
pub struct FragmentRow {
    /// Fragment id.
    pub id: String,
    /// Group id, if any.
    pub group: Option<String>,
    /// Owning file id.
    pub file_id: String,
    /// Serialized range.
    pub range_json: String,
    /// Content kind.
    pub content_kind: String,
    /// Text content, if any.
    pub content_text: Option<String>,
    /// Symbol fields.
    pub symbol_type: Option<String>,
    /// Symbol fields.
    pub symbol_name: Option<String>,
    /// Symbol fields.
    pub scope: Option<String>,
    /// Symbol fields.
    pub signature: Option<String>,
    /// Symbol fields.
    pub doc: Option<String>,
    /// Symbol fields.
    pub modifiers: String,
    /// Markdown fields.
    pub heading: Option<String>,
    /// Markdown fields.
    pub heading_level: Option<i64>,
}

impl FragmentRow {
    pub(crate) fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            group: row.get(1)?,
            file_id: row.get(2)?,
            range_json: row.get(3)?,
            content_kind: row.get(4)?,
            content_text: row.get(5)?,
            symbol_type: row.get(6)?,
            symbol_name: row.get(7)?,
            scope: row.get(8)?,
            signature: row.get(9)?,
            doc: row.get(10)?,
            modifiers: row.get(11)?,
            heading: row.get(12)?,
            heading_level: row.get(13)?,
        })
    }
}

/// Recall filter pushed into fragment queries.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FragmentFilter {
    /// File allow-list (`None` = no path selection; `Some([])` = no files).
    pub file_ids: Option<Vec<String>>,
    /// Group allow-list (force-track targeting).
    pub group_ids: Vec<String>,
    /// Symbol-name allow-list.
    pub symbol_names: Vec<String>,
    /// Symbol-type allow-list.
    pub symbol_types: Vec<String>,
    /// Modification-time window (ms epoch).
    pub modified_after: Option<i64>,
    /// Modification-time window (ms epoch).
    pub modified_before: Option<i64>,
}

/// One ranked recall hit (rank assignment stays with the recall loop).
#[derive(Debug, Clone, PartialEq)]
pub struct ScoredFragment {
    /// Fragment id.
    pub id: String,
    /// Owning file id.
    pub file_id: String,
    /// Raw score (higher is better; scale varies by axis).
    pub score: f64,
}

/// One fragment vector row: id, file id, legacy FP32 blob, int8 blob.
pub(crate) type FragmentVectorRow = (String, String, Option<Vec<u8>>, Option<Vec<u8>>);

/// Shared pushdown: file allow-list, symbol allow-lists, mtime window.
/// `frag_alias`/`file_alias` qualify the joined `fragments`/`files`.
pub(crate) fn append_fragment_filter(
    sql: &mut String,
    values: &mut Vec<rusqlite::types::Value>,
    filter: &FragmentFilter,
    param: &mut usize,
) {
    use rusqlite::types::Value;
    let mut push_ids = |column: &str, ids: &[String]| {
        if ids.is_empty() {
            sql.push_str(" AND 1 = 0");
            return;
        }
        let placeholders: Vec<String> =
            (0..ids.len()).map(|i| format!("?{}", *param + i)).collect();
        let _ = write!(sql, " AND {column} IN ({})", placeholders.join(","));
        values.extend(ids.iter().map(|id| Value::Text(id.clone())));
        *param += ids.len();
    };
    if let Some(ids) = &filter.file_ids {
        push_ids("f.file_id", ids);
    }
    if !filter.group_ids.is_empty() {
        push_ids("f.grp", &filter.group_ids);
    }
    if !filter.symbol_names.is_empty() {
        push_ids("f.symbol_name", &filter.symbol_names);
    }
    if !filter.symbol_types.is_empty() {
        push_ids("f.symbol_type", &filter.symbol_types);
    }
    if let Some(after) = filter.modified_after {
        let _ = write!(sql, " AND fl.last_modified_time >= ?{param}");
        values.push(Value::Integer(after));
        *param += 1;
    }
    if let Some(before) = filter.modified_before {
        let _ = write!(sql, " AND fl.last_modified_time <= ?{param}");
        values.push(Value::Integer(before));
        *param += 1;
    }
}

/// FTS5 column weights for fragment recall, in DDL column order
/// (`content_text, symbol_name, doc, cjk_text`). Symbol-first:
/// definitions outrank mentions (existing tie-break doctrine).
pub const FTS_COLUMN_WEIGHTS: [f64; 4] = [1.0, 2.0, 1.0, 1.0];

/// Build the FTS5 `MATCH` expression for a query: ASCII tokens hit the
/// text/symbol columns, CJK runs hit the bigram column (P0 `cjk-bigram`
/// contract). Returns `None` when nothing is indexable — callers return
/// empty (never match-all). Tokenizing/quoting compose the shared
/// `common_core::string` helpers; only the column bindings are
/// fragment-specific.
#[must_use]
pub fn build_fts_match(query: &str) -> Option<String> {
    use common_core::string::{cjk_bigrams, fts_match_tokens, fts_quote};
    let ascii = fts_match_tokens(query);
    let bigrams = cjk_bigrams(query);
    let mut parts = Vec::new();
    if !ascii.is_empty() {
        let or: Vec<String> = ascii.iter().map(|t| fts_quote(t)).collect();
        parts.push(format!(
            "{{content_text symbol_name doc}} : ({})",
            or.join(" OR ")
        ));
    }
    if !bigrams.is_empty() {
        let or: Vec<String> = bigrams.iter().map(|b| fts_quote(b)).collect();
        parts.push(format!("cjk_text : ({})", or.join(" OR ")));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" OR "))
    }
}

/// AND-first precision variant of [`build_fts_match`]: conjunction
/// within each axis, OR across axes. Empty exactly when OR is empty.
#[must_use]
pub fn build_fts_match_and(query: &str) -> Option<String> {
    use common_core::string::{cjk_bigrams, fts_match_tokens, fts_quote};
    let ascii = fts_match_tokens(query);
    let bigrams = cjk_bigrams(query);
    let mut parts = Vec::new();
    if !ascii.is_empty() {
        let and: Vec<String> = ascii.iter().map(|t| fts_quote(t)).collect();
        parts.push(format!(
            "{{content_text symbol_name doc}} : ({})",
            and.join(" AND ")
        ));
    }
    if !bigrams.is_empty() {
        let and: Vec<String> = bigrams.iter().map(|b| fts_quote(b)).collect();
        parts.push(format!("cjk_text : ({})", and.join(" AND ")));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" OR "))
    }
}

/// Cold-start manifest for the fragment HNSW (H-59c shape, minimal).
/// The H-56 dump (`index.hnsw.graph/data/meta.json`) carries the graph;
/// this carries everything needed to validate + reattach it: dims for
/// the load descriptor, counts + corpus fingerprint for staleness, and
/// the position-aligned identity maps the graph alone cannot restore.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct FragmentHnswManifest {
    dims: usize,
    embedded_count: i64,
    graph_len: usize,
    corpus_fp: String,
    keys: Vec<String>,
    hashes: Vec<String>,
    basename: String,
}

/// Synchronous upsert staging: the LSM memtable half of the fragment
/// vector path. Fresh vectors land here in microseconds (post-commit,
/// so every staged id is already a live SQL row); the graph is the
/// bulk tier fed by rebuilds and drains. Re-ingest updates in place
/// (no growth); a full memtable refuses with `MemtableFull` (the
/// caller mini-drains through the direct graph insert — never
/// eviction, which would lose rows with no stale marker). Capacity
/// is uncalibrated until the M7c/M8 measurement (scan cost + drain
/// throughput); the per-query scan stays exact either way.
pub(crate) const STAGED_MEMTABLE_CAP: usize = 2048;

/// Staging full: fall back to the direct graph insert (bounded
/// synchronous mini-drain of one), never eviction.
#[derive(Debug)]
pub(crate) struct MemtableFull;

/// Process-local staged vectors keyed by fragment id: identity triple
/// (positions for deterministic scan order) plus the full-precision
/// vectors the exact staged scan reads. Not persisted, not shared
/// across corpora — one memtable per fragment index.
pub(crate) struct StagedMemtable {
    keys: search_vector::key_index::KeyIndex<String>,
    vectors: Vec<Vec<f32>>,
}

impl StagedMemtable {
    pub(crate) fn new() -> Self {
        Self {
            keys: search_vector::key_index::KeyIndex::new(),
            vectors: Vec::new(),
        }
    }

    /// Test observability until the drain (which consumes staging in
    /// production code) lands.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        debug_assert_eq!(self.keys.len(), self.vectors.len());
        self.keys.len()
    }

    /// Append-or-update: re-ingest refreshes hash + vector in place
    /// (position stable); new ids append while under cap.
    pub(crate) fn stage(
        &mut self,
        id: String,
        vector: Vec<f32>,
        hash: [u8; 32],
    ) -> Result<(), MemtableFull> {
        if let Some(position) = self.keys.set_hash(&id, hash) {
            debug_assert!(position < self.vectors.len());
            self.vectors[position] = vector;
            return Ok(());
        }
        if self.keys.len() >= STAGED_MEMTABLE_CAP {
            return Err(MemtableFull);
        }
        let placed = self.keys.insert(id, hash);
        debug_assert_eq!(placed, self.vectors.len());
        self.vectors.push(vector);
        Ok(())
    }

    /// Exact cosine scan over staged vectors (per-row dims guard —
    /// foreign-dims rows skip exactly like the SQL exact path),
    /// insertion order (deterministic for a fixed op sequence).
    /// Returns `(id, distance, staged-hash)` triples: the hash lets the
    /// merge verify against live bytes without re-locking (a concurrent
    /// re-stage can only cause drops, never wrong hits).
    pub(crate) fn scan(&self, query: &[f32], k: usize) -> Vec<(String, f32, [u8; 32])> {
        debug_assert_eq!(self.keys.len(), self.vectors.len());
        let hits = vector::knn_brute_force(
            query,
            self.keys
                .keys()
                .iter()
                .zip(self.vectors.iter())
                .map(|(id, vec)| (id.clone(), vec.as_slice())),
            k,
        );
        hits.into_iter()
            .map(|(id, dist)| {
                let hash = self
                    .keys
                    .lookup(&id)
                    .and_then(|position| self.keys.hashes().get(position).copied())
                    .unwrap_or([0u8; 32]);
                (id, dist, hash)
            })
            .collect()
    }

    /// Retire exactly the entries unchanged since `snapshot`
    /// (`(id, hash)` pairs, typically the drain's or rebuild's
    /// pre-pass snapshot): re-staged entries (new hash), new
    /// entries, and unknown ids are left alone. The commit step of
    /// every convergence path — concurrent upserts are never
    /// disturbed, and a kill between retire and graph-insert can
    /// only strand a row in SQL (served exact till the next
    /// rebuild), never lose it and never duplicate it.
    /// Returns the retired count.
    pub(crate) fn retire_if_unchanged(&mut self, snapshot: &[(String, [u8; 32])]) -> usize {
        let mut retired = 0_usize;
        for (id, hash) in snapshot {
            let unchanged = match self.keys.lookup(id) {
                Some(position) => self.keys.hashes().get(position) == Some(hash),
                None => false,
            };
            if !unchanged {
                continue;
            }
            // Single-mutation pair: the key removal reports its
            // position, and the parallel vector drops the same slot —
            // no double lookup, no desync window.
            if let Some(position) = self.keys.remove(id) {
                self.vectors.swap_remove(position);
                retired += 1;
            }
        }
        retired
    }

    /// Owned oldest-first snapshot for the time-boxed drain (brief
    /// clone under the staged guard; the drain verifies each entry
    /// against live SQL before graphing it).
    pub(crate) fn snapshot(&self) -> Vec<(String, Vec<f32>, [u8; 32])> {
        debug_assert_eq!(self.keys.len(), self.vectors.len());
        self.keys
            .keys()
            .iter()
            .zip(self.vectors.iter())
            .zip(self.keys.hashes().iter())
            .map(|((id, vec), hash)| (id.clone(), vec.clone(), *hash))
            .collect()
    }
}

impl super::GuidanceSearchDb {
    /// Fragment rows committed: the live retrieval-unit count behind the
    /// MCP `node_count` key (the shared `nodes` document store is
    /// written by `sync_from_dir`, not by the fragment sync).
    pub fn fragment_count(&self) -> Result<i64, VectorDbError> {
        let count =
            self.docs
                .sqlite_store()
                .query_row("SELECT COUNT(*) FROM fragments", &[], |row| {
                    row.get::<_, i64>(0)
                })?;
        Ok(count.unwrap_or(0))
    }

    /// Fragments carrying a vector (FP32 or quantized): the live count
    /// behind the MCP `embedding_count` key.
    pub fn embedded_fragment_count(&self) -> Result<i64, VectorDbError> {
        let count = self.docs.sqlite_store()
            .query_row(
                "SELECT COUNT(*) FROM fragments WHERE embedding IS NOT NULL OR embedding_q8 IS NOT NULL",
                &[],
                |row| row.get::<_, i64>(0),
            )?;
        Ok(count.unwrap_or(0))
    }

    /// Stored fragments with no vector (FP32 or quantized), id-ordered
    /// and bounded: the embed backfill's candidate pool. Callers select
    /// semantic units from these rows; the status table decides which
    /// ones are actually due. `None` reads the whole pool (SQLite
    /// `LIMIT -1`); prefer a bound on interactive paths.
    pub fn fragments_without_vectors(
        &self,
        limit: Option<usize>,
    ) -> Result<Vec<FragmentRow>, VectorDbError> {
        let bound = limit.map_or(-1, |value| value as i64);
        self.docs
            .sqlite_store()
            .query_rows(
                "SELECT id, grp, file_id, range_json, content_kind, content_text,
                        symbol_type, symbol_name, scope, signature, doc, modifiers,
                        heading, heading_level
                 FROM fragments
                 WHERE embedding IS NULL AND embedding_q8 IS NULL
                 ORDER BY id ASC LIMIT ?1",
                params![bound],
                FragmentRow::from_row,
            )
            .map_err(VectorDbError::from)
    }

    /// Subset of `ids` whose fragment rows actually store a vector.
    /// Chunked past the host-parameter cap; empty input short-circuits.
    /// Lets the embed backfill tell "embedded with these bytes" apart
    /// from "receipt says ready but the vector row is gone".
    pub fn fragment_ids_with_vectors(
        &self,
        ids: &[String],
    ) -> Result<std::collections::HashSet<String>, VectorDbError> {
        let mut out = std::collections::HashSet::new();
        for chunk in ids.chunks(500) {
            if chunk.is_empty() {
                continue;
            }
            let values: Vec<rusqlite::types::Value> = chunk
                .iter()
                .map(|id| rusqlite::types::Value::Text(id.clone()))
                .collect();
            let found: Vec<String> = self
                .docs
                .sqlite_store()
                .with_conn(|conn| {
                    fluent_db::query::query_rows_from_iter(
                        conn,
                        &format!(
                            "SELECT id FROM fragments WHERE id IN ({}) \
                             AND (embedding IS NOT NULL OR embedding_q8 IS NOT NULL)",
                            fluent_db::sqlite::in_clause_or_null(chunk.len())
                        ),
                        values,
                        |row| row.get::<_, String>(0),
                    )
                })
                .map_err(VectorDbError::from)?;
            out.extend(found);
        }
        Ok(out)
    }

    /// Store backfill vectors: quantized bytes only (the same convention
    /// as the ingest writer), FP32 cleared. One transaction; ids are
    /// unique so exactly one row updates per input.
    pub fn store_fragment_vectors(
        &self,
        rows: &[(String, Vec<f32>)],
    ) -> Result<usize, VectorDbError> {
        if rows.is_empty() {
            return Ok(0);
        }
        let count = self
            .docs
            .sqlite_store()
            .transaction(|tx| {
                for (id, vector) in rows {
                    let quantized = vector::QuantizedEmbedding::from_f32(vector);
                    let bytes = vector::quantized_to_bytes(&quantized);
                    fluent_db::query::execute(
                        tx,
                        "UPDATE fragments SET embedding = NULL, embedding_q8 = ?1 WHERE id = ?2",
                        params![bytes, id],
                    )?;
                }
                Ok(rows.len())
            })
            .map_err(VectorDbError::from)?;
        // Post-commit (conn released — R9): feed the new vectors to the
        // fragment HNSW. Superseded points stay in the graph; verify-by-
        // hash drops them at query time.
        for (id, vector) in rows {
            let quantized = vector::QuantizedEmbedding::from_f32(vector);
            let bytes = vector::quantized_to_bytes(&quantized);
            self.fragment_hnsw_insert(id, vector, &bytes);
        }
        Ok(count)
    }

    /// Sync all JSON files from a directory into the shared `nodes`
    /// document store. Walks JSON files, parses each document, upserts
    /// into the database with a change-gate fingerprint, and rebuilds
    /// the HNSW index after sync. Generic primitive: any consumer may
    /// call it; guidance's live sync path does not.
    pub fn sync_from_dir(&self, json_dir: &std::path::Path) -> Result<usize, VectorDbError> {
        if !json_dir.is_dir() {
            return Ok(0);
        }

        let mut json_files = Vec::new();
        common_core::walk::walk_files(json_dir, &["json"], |path| {
            json_files.push(path.to_path_buf());
        });
        let fingerprint = node_sync_fingerprint(&json_files);
        // Change gate: member docs untouched since the last successful
        // sync rebuild nothing. Count-zero always runs (an emptied doc
        // dir must still clear stale nodes — never a false-fresh skip
        // over a clear). A corrupt/missing watermark fails open toward
        // the rebuild: wasted time, never stale rows.
        let fresh = self
            .read_node_sync_watermark()
            .ok()
            .flatten()
            .is_some_and(|mark| mark == fingerprint);
        if fingerprint.file_count > 0 && fresh {
            return Ok(0);
        }

        // Build the whole batch first: duplicates are a property of the docs,
        // so one set replaces a SELECT per member; one transaction writes it.
        struct NodeRow {
            name: String,
            source: String,
            signature: Option<String>,
            comment: Option<String>,
            module: String,
            language: String,
        }
        let mut rows: Vec<NodeRow> = Vec::new();
        let mut seen: HashSet<(String, Option<String>)> = HashSet::new();
        for path in &json_files {
            let content = common_core::io::read_to_string_err(path).map_err(DbError::Io)?;
            // Sidecar receipts ride on the first line; only the JSON
            // body parses here. The header manifest feeds the GEN gate.
            let (_header, body) = fluent_types::sidecar::strip_header(&content);
            if body.trim().is_empty() {
                continue;
            }

            let doc: serde_json::Value = serde_json::from_str(body)
                .map_err(|e| DbError::Data(format!("failed to parse {}: {e}", path.display())))?;

            let source = doc["meta"]["source"].as_str().unwrap_or("").to_string();
            let module = doc["meta"]["module"].as_str().unwrap_or("").to_string();
            let language = doc["meta"]["language"]
                .as_str()
                .unwrap_or("zig")
                .to_string();
            let comment = doc["comment"].as_str().map(str::to_string);

            // Skip duplicates where (name, signature) already exists. This
            // handles multiple JSON files for the same source (e.g.
            // `guidance/src/...` vs `src/guidance/src/...`).
            if let Some(members) = doc["members"].as_array() {
                for member in members {
                    let name = member["name"].as_str().unwrap_or("").to_string();
                    let signature = member["signature"].as_str().map(str::to_string);
                    if !seen.insert((name.clone(), signature.clone())) {
                        continue;
                    }
                    let member_comment = member["comment"].as_str().map(str::to_string);
                    rows.push(NodeRow {
                        name,
                        source: source.clone(),
                        signature,
                        comment: member_comment.or_else(|| comment.clone()),
                        module: module.clone(),
                        language: language.clone(),
                    });
                }
            }
        }

        let synced = self.docs.sqlite_store().transaction(|tx| {
            // Clear existing nodes before re-sync to avoid stale duplicates.
            fluent_db::query::execute(tx, "DELETE FROM nodes", [])?;
            let mut insert = tx.prepare(
                "INSERT INTO nodes (name, source, signature, comment, module, language)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for row in &rows {
                insert.execute(rusqlite::params![
                    row.name,
                    row.source,
                    row.signature,
                    row.comment,
                    row.module,
                    row.language
                ])?;
            }
            Ok(rows.len())
        })?;

        // Rebuild HNSW index after releasing the conn lock
        if synced > 0 {
            let _ = self.rebuild_hnsw();
        }
        // The watermark advances only on success: a crash anywhere
        // above leaves the old mark, so the next sync rebuilds and the
        // rows always converge. Written even when `synced == 0` — an
        // all-empty doc dir is a converged state, not a failure.
        if fingerprint.file_count > 0 {
            self.write_node_sync_watermark(&fingerprint)?;
        }

        Ok(synced)
    }

    /// Read the last successful node-sync watermark, if any. Corrupt
    /// values read as absent (the caller fails open toward a rebuild).
    fn read_node_sync_watermark(&self) -> Result<Option<NodeSyncFingerprint>, VectorDbError> {
        let value: Option<String> = self
            .docs
            .sqlite_store()
            .query_row(
                "SELECT value FROM sync_state WHERE key = 'node_sync'",
                &[],
                |row| row.get(0),
            )
            .map_err(VectorDbError::from)?;
        Ok(value.and_then(|value| {
            let mut parts = value.splitn(3, ':');
            Some(NodeSyncFingerprint {
                max_mtime_ns: parts.next()?.parse().ok()?,
                file_count: parts.next()?.parse().ok()?,
                gen_hash: parts.next()?.to_string(),
            })
        }))
    }

    /// Persist the node-sync watermark after a successful rebuild.
    fn write_node_sync_watermark(
        &self,
        fingerprint: &NodeSyncFingerprint,
    ) -> Result<(), VectorDbError> {
        let value = format!(
            "{}:{}:{}",
            fingerprint.max_mtime_ns, fingerprint.file_count, fingerprint.gen_hash
        );
        self.docs
            .sqlite_store()
            .execute(
                "INSERT OR REPLACE INTO sync_state (key, value) VALUES ('node_sync', ?1)",
                rusqlite::params![value],
            )
            .map_err(VectorDbError::from)?;
        Ok(())
    }

    // -- P1 fragment index (fragment tables) ----------------------------------

    /// Replace a file's fragments: delete-by-file (fragments, lemmas, FTS
    /// rows via triggers) then insert the file row, fragments, and lemmas
    /// atomically. Returns the fragment count.
    pub fn upsert_fragments(
        &self,
        file: &FileRecord,
        fragments: &[FragmentRecord],
        lemmas: &[FragmentLemma],
    ) -> Result<usize, VectorDbError> {
        self.docs.sqlite_store()
            .transaction(|tx| {
                use rusqlite::params;
                fluent_db::query::execute(
                    tx,
                    "DELETE FROM fragment_lemmas WHERE fragment_rowid IN (SELECT rowid FROM fragments WHERE file_id = ?1)",
                    params![file.id],
                )?;
                fluent_db::query::execute(
                    tx,
                    "DELETE FROM fragment_phrases WHERE file_id = ?1",
                    params![file.id],
                )?;
                fluent_db::query::execute(
                    tx,
                    "DELETE FROM fragments WHERE file_id = ?1",
                    params![file.id],
                )?;
                fluent_db::query::execute(
                    tx,
                    "INSERT OR REPLACE INTO files
                     (id, absolute_path, relative_path, root_path, size_bytes, last_modified_time, kind, format,
                      content_hash, index_status, fail_count, last_error, indexed_time)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 0, NULL,
                             CASE WHEN ?10 = 'indexed' THEN strftime('%s','now') * 1000 ELSE NULL END)",
                    params![
                        file.id,
                        file.absolute_path,
                        file.relative_path,
                        file.root_path,
                        file.size_bytes as i64,
                        file.last_modified_time,
                        file.kind,
                        file.format,
                        file.content_hash,
                        file.index_status.as_deref().unwrap_or("indexed"),
                    ],
                )?;
                for fragment in fragments {
                    // P6 int8: new rows store quantized bytes only
                    // (`dims + 8` vs `4 * dims` FP32); legacy FP32 rows
                    // stay readable through the read fallback.
                    let embedding_q8 = fragment
                        .embedding
                        .as_deref()
                        .map(vector::QuantizedEmbedding::from_f32)
                        .map(|quantized| vector::quantized_to_bytes(&quantized));
                    fluent_db::query::execute(
                        tx,
                        "INSERT INTO fragments
                         (id, grp, file_id, range_json, content_kind, content_text, cjk_text,
                          symbol_type, symbol_name, scope, signature, doc, modifiers,
                          heading, heading_level, embedding, embedding_q8)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, NULL, ?16)",
                        params![
                            fragment.id,
                            fragment.group,
                            fragment.file_id,
                            fragment.range_json,
                            fragment.content_kind,
                            fragment.content_text,
                            fragment.cjk_text,
                            fragment.symbol_type,
                            fragment.symbol_name,
                            fragment.scope,
                            fragment.signature,
                            fragment.doc,
                            fragment.modifiers,
                            fragment.heading,
                            fragment.heading_level,
                            embedding_q8,
                        ],
                    )?;
                }
                // One prepared statement per file: the lemma batch is the
                // hot path (hundreds of rows per source file). Fragment and
                // term ids resolve to integers once per file and cache.
                let mut rowid_of: HashMap<&str, i64> = HashMap::new();
                for fragment in fragments {
                    let rowid: Option<i64> = fluent_db::query::query_row(
                        tx,
                        "SELECT rowid FROM fragments WHERE id = ?1",
                        params![fragment.id],
                        |row| row.get(0),
                    )?;
                    if let Some(rowid) = rowid {
                        rowid_of.insert(fragment.id.as_str(), rowid);
                    }
                }
                let mut term_of: HashMap<String, i64> = HashMap::new();
                let mut insert_lemma = tx.prepare_cached(
                    "INSERT OR REPLACE INTO fragment_lemmas (fragment_rowid, lemma_id, confidence)
                     VALUES (?1, ?2, ?3)",
                )?;
                for lemma in lemmas {
                    let Some(fragment_rowid) = rowid_of.get(lemma.fragment_id.as_str()) else {
                        continue;
                    };
                    let lemma_id = Self::lemma_term_id(tx, &mut term_of, &lemma.lemma)?;
                    insert_lemma.execute(params![fragment_rowid, lemma_id, lemma.confidence])?;
                }
                Ok(fragments.len())
            })
            .map_err(VectorDbError::from)?;
        // Post-commit (conn released — R9): feed the new vectors to the
        // fragment HNSW. Re-ingest duplicates stay in the graph under the
        // same TEXT ids; verify-by-hash drops the stale points at query
        // time, so no removal pass is needed here.
        for fragment in fragments {
            if let Some(embedding) = fragment.embedding.as_deref() {
                let quantized = vector::QuantizedEmbedding::from_f32(embedding);
                let bytes = vector::quantized_to_bytes(&quantized);
                self.fragment_hnsw_insert(&fragment.id, embedding, &bytes);
            }
        }
        Ok(fragments.len())
    }

    /// Freshness fingerprint of a file's committed fragment row.
    ///
    /// Mirrors exactly what `GuidanceSearchDb::upsert_fragments` stores
    /// (`size_bytes`, `last_modified_time`) plus whether any fragment
    /// already carries an embedding — so callers can skip re-ingesting
    /// unchanged files, but still re-ingest when a newly configured
    /// embedder has vectors to backfill. `None` when the file was never
    /// ingested. One indexed-PK row read; no allocation beyond the id.
    ///
    /// Caveat (shared with member-gen staleness): the fingerprint is
    /// size+mtime, not a content hash — a same-size rewrite inside one
    /// mtime tick still re-ingests (mtime moves), but a content swap
    /// that preserves both size and mtime (`cp -p` of different bytes)
    /// reads as fresh. Change detection, not content addressing.
    pub fn fragment_freshness(
        &self,
        file_id: &str,
    ) -> Result<Option<FragmentFreshness>, VectorDbError> {
        let row: Option<(i64, i64, i64)> = self
            .docs
            .sqlite_store()
            .query_row(
                "SELECT size_bytes, last_modified_time,
                  EXISTS(SELECT 1 FROM fragments WHERE file_id = files.id
                         AND (embedding IS NOT NULL OR embedding_q8 IS NOT NULL))
                 FROM files WHERE id = ?1",
                rusqlite::params![file_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(VectorDbError::from)?;
        Ok(row.map(|(size, mtime, embedded)| FragmentFreshness {
            // A corrupt negative size can never match a real file:
            // fail open toward re-ingest, never toward a stale skip.
            size_bytes: u64::try_from(size).unwrap_or(u64::MAX),
            last_modified_time: mtime,
            embedded: embedded != 0,
        }))
    }

    /// Freshness fingerprints for every indexed file in one pass: the
    /// bulk form of `GuidanceSearchDb::fragment_freshness` for the sync
    /// change gate. One file-table scan plus one embedded-set scan
    /// instead of a probe per file — a per-file loop here costs seconds
    /// on thousand-file trees while the scans cost milliseconds.
    pub fn all_fragment_freshness(
        &self,
    ) -> Result<HashMap<String, FragmentFreshness>, VectorDbError> {
        let rows: Vec<(String, i64, i64)> = self
            .docs
            .sqlite_store()
            .query_rows(
                "SELECT id, size_bytes, last_modified_time FROM files",
                &[],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(VectorDbError::from)?;
        let embedded: HashSet<String> = self
            .docs
            .sqlite_store()
            .query_rows(
                "SELECT DISTINCT file_id FROM fragments
                 WHERE embedding IS NOT NULL OR embedding_q8 IS NOT NULL",
                &[],
                |row| row.get(0),
            )
            .map_err(VectorDbError::from)?
            .into_iter()
            .collect();
        Ok(rows
            .into_iter()
            .map(|(id, size, mtime)| {
                (
                    id.clone(),
                    FragmentFreshness {
                        size_bytes: u64::try_from(size).unwrap_or(u64::MAX),
                        last_modified_time: mtime,
                        embedded: embedded.contains(&id),
                    },
                )
            })
            .collect())
    }

    /// Merge FTS segments left by bulk inserts. Call once per bulk pass;
    /// per-file callers would pay a whole-index merge each time.
    pub fn optimize_fts(&self) -> Result<(), VectorDbError> {
        self.docs.sqlite_store().execute(
            "INSERT INTO fragments_fts(fragments_fts) VALUES('optimize')",
            &[],
        )?;
        Ok(())
    }

    /// Insert or replace lemma rows without touching fragments.
    pub fn insert_fragment_lemmas(&self, lemmas: &[FragmentLemma]) -> Result<usize, VectorDbError> {
        self.docs
            .sqlite_store()
            .transaction(|tx| {
                let mut term_of: HashMap<String, i64> = HashMap::new();
                let mut insert = tx.prepare_cached(
                    "INSERT OR REPLACE INTO fragment_lemmas (fragment_rowid, lemma_id, confidence)
                     VALUES (?1, ?2, ?3)",
                )?;
                for lemma in lemmas {
                    let fragment_rowid: Option<i64> = fluent_db::query::query_row(
                        tx,
                        "SELECT rowid FROM fragments WHERE id = ?1",
                        params![lemma.fragment_id],
                        |row| row.get(0),
                    )?;
                    let Some(fragment_rowid) = fragment_rowid else {
                        continue;
                    };
                    let lemma_id = Self::lemma_term_id(tx, &mut term_of, &lemma.lemma)?;
                    insert
                        .execute(params![fragment_rowid, lemma_id, lemma.confidence])
                        .map_err(DbError::from)?;
                }
                Ok(lemmas.len())
            })
            .map_err(VectorDbError::from)
    }

    /// Call-graph recall: FTS over the symbol restricted to files
    /// whose recorded calls name it. Empty when no caller is
    /// recorded (never match-all).
    pub fn search_callers(
        &self,
        symbol: &str,
        limit: usize,
        filter: &FragmentFilter,
    ) -> Result<Vec<ScoredFragment>, VectorDbError> {
        let mut callers = self.files_calling(symbol)?;
        if let Some(ids) = &filter.file_ids {
            callers.retain(|id| ids.contains(id));
        }
        if callers.is_empty() {
            return Ok(Vec::new());
        }
        let mut scoped = filter.clone();
        scoped.file_ids = Some(callers);
        self.search_fts(symbol, limit, &scoped)
    }

    /// Ranked lexical recall over the FTS5 index. Scores are `-bm25`
    /// (higher is better); recall assigns 1-based ranks. An unindexable
    /// query yields no rows (never match-all).
    pub fn search_fts(
        &self,
        query: &str,
        limit: usize,
        filter: &FragmentFilter,
    ) -> Result<Vec<ScoredFragment>, VectorDbError> {
        let Some(or_expr) = build_fts_match(query) else {
            return Ok(Vec::new());
        };
        // AND-first precision pass; OR fallback preserves recall when
        // no fragment carries every term (never-empty by design).
        if let Some(and_expr) = build_fts_match_and(query) {
            if and_expr != or_expr {
                let hits = self.search_fts_expr(&and_expr, limit, filter)?;
                if !hits.is_empty() {
                    return Ok(hits);
                }
            }
        }
        self.search_fts_expr(&or_expr, limit, filter)
    }

    /// Ranked lexical recall for one FTS5 `MATCH` expression. Scores
    /// are `-bm25` (higher is better); recall assigns 1-based ranks.
    /// Column weights are [`FTS_COLUMN_WEIGHTS`], baked per query.
    fn search_fts_expr(
        &self,
        match_expr: &str,
        limit: usize,
        filter: &FragmentFilter,
    ) -> Result<Vec<ScoredFragment>, VectorDbError> {
        let mut sql = format!(
            "SELECT f.id, f.file_id, bm25(fragments_fts, {}, {}, {}, {}) AS r \
             FROM fragments_fts JOIN fragments f ON f.rowid = fragments_fts.rowid \
             LEFT JOIN files fl ON fl.id = f.file_id \
             WHERE fragments_fts MATCH ?1",
            FTS_COLUMN_WEIGHTS[0],
            FTS_COLUMN_WEIGHTS[1],
            FTS_COLUMN_WEIGHTS[2],
            FTS_COLUMN_WEIGHTS[3],
        );
        let mut values = vec![rusqlite::types::Value::Text(match_expr.to_owned())];
        let mut param = 2;
        append_fragment_filter(&mut sql, &mut values, filter, &mut param);
        // Deterministic tie-break independent of ingest order and
        // rowids: parallel waves insert in unstable order, so rank
        // ties must never resolve by rowid. Relative path and range
        // are content-stable (absolute ids are not — they embed the
        // workspace root), and the fragment id settles the rest.
        let _ = write!(
            sql,
            " ORDER BY r ASC, fl.relative_path ASC, f.range_json ASC, f.id ASC LIMIT ?{param}"
        );
        values.push(rusqlite::types::Value::Integer(limit as i64));
        self.docs
            .sqlite_store()
            .with_conn(|conn| {
                fluent_db::query::query_rows_from_iter(conn, &sql, values, |row| {
                    let rank_value: f64 = row.get(2)?;
                    Ok(ScoredFragment {
                        id: row.get(0)?,
                        file_id: row.get(1)?,
                        score: -rank_value,
                    })
                })
            })
            .map_err(VectorDbError::from)
    }

    /// Lemma dictionary entry point: the id for one lemma string, creating
    /// the term row on first use. Callers batch through a per-file cache.
    pub(super) fn lemma_term_id(
        tx: &rusqlite::Transaction<'_>,
        cache: &mut HashMap<String, i64>,
        lemma: &str,
    ) -> Result<i64, DbError> {
        if let Some(id) = cache.get(lemma) {
            return Ok(*id);
        }
        tx.execute(
            "INSERT OR IGNORE INTO lemma_terms(lemma) VALUES (?1)",
            rusqlite::params![lemma],
        )
        .map_err(DbError::from)?;
        let id: i64 = tx
            .query_row(
                "SELECT id FROM lemma_terms WHERE lemma = ?1",
                rusqlite::params![lemma],
                |row| row.get(0),
            )
            .map_err(DbError::from)?;
        cache.insert(lemma.to_string(), id);
        Ok(id)
    }

    /// Ranked vector recall: HNSW candidate generation with verify-by-hash
    /// and exact brute-force fallback (H-59). The ANN path serves only
    /// when the graph is built and above the adaptive threshold; every
    /// hit is verified by content hash against live bytes (stale
    /// duplicates and purged rows can never surface), with deterministic
    /// `(distance, id)` order. Anything short or suspicious falls back
    /// to the exact scan — recall never depends on the graph.
    pub fn search_vector_fragments(
        &self,
        embedding: &[f32],
        limit: usize,
        filter: &FragmentFilter,
    ) -> Result<Vec<ScoredFragment>, VectorDbError> {
        if let Some(hits) = self.search_vector_fragments_ann(embedding, limit, filter)? {
            return Ok(hits);
        }
        self.search_vector_fragments_exact(embedding, limit, filter)
    }

    /// Filtered ANN recall. `Ok(None)` means "take the exact fallback":
    /// unbuilt/small graph, narrow filters (brute force is cheaper), or
    /// any verification shortfall. `Ok(Some(hits))` is verified live and
    /// deterministically ordered.
    fn search_vector_fragments_ann(
        &self,
        embedding: &[f32],
        limit: usize,
        filter: &FragmentFilter,
    ) -> Result<Option<Vec<ScoredFragment>>, VectorDbError> {
        if limit == 0 || embedding.is_empty() {
            return Ok(Some(Vec::new()));
        }
        // Single dispatch verdict (COST axis: scale only): unbuilt and
        // below-threshold corpora take the exact fallback; drift (insert
        // skips) is producer-self-doubt — same fallback now, and the
        // distinct verdict tells ensure/drain (not this path) to rebuild.
        match search_vector::hnsw::AdaptiveHnsw::for_fragments().dispatch_detailed(
            self.fragment_hnsw.is_built(),
            self.fragment_hnsw.len(),
            self.fragment_hnsw_skips
                .load(std::sync::atomic::Ordering::Relaxed)
                != 0,
        ) {
            search_vector::hnsw::Dispatch::Hnsw => {}
            search_vector::hnsw::Dispatch::BruteForce
            | search_vector::hnsw::Dispatch::VerifyRequired => return Ok(None),
        }
        // Single-dims domain: a query/index dims mismatch falls back to
        // the exact per-row skipping scan. Production is homogeneous
        // (generation-gated rotation wipes + re-ingests).
        if self.fragment_hnsw.dims() != embedding.len() {
            return Ok(None);
        }
        let allowed = self.fragment_allow_list(filter)?;
        if let Some(ids) = &allowed {
            if ids.is_empty() {
                return Ok(Some(Vec::new()));
            }
            if ids.len() <= limit {
                return Ok(None);
            }
        }
        // Headroom absorbs verify-dropped stale points; any remaining
        // shortfall falls back to the exact scan below. Uncalibrated
        // (M8.2 measures shortfall-rate vs factor on real distribution).
        let k = Self::ann_probe_depth(limit);
        let ef = search_vector::hnsw::default_ef(k);
        self.fragment_ann_probe(embedding, limit, k, ef, allowed.as_deref())
    }

    /// ANN tier with explicit probe depth + beam: the calibration seam
    /// for ef/headroom sweeps (production calls it with the pinned
    /// `ann_probe_depth`/`default_ef` values). `allowed` is the
    /// precomputed live-SQL allow-list (`None` = unfiltered). Behavior
    /// is the former `search_vector_fragments_ann` body, verbatim.
    pub(crate) fn fragment_ann_probe(
        &self,
        embedding: &[f32],
        limit: usize,
        k: usize,
        ef: usize,
        allowed: Option<&[usize]>,
    ) -> Result<Option<Vec<ScoredFragment>>, VectorDbError> {
        let pairs = self
            .fragment_hnsw
            .search_filtered_with_ef(embedding, k, ef, allowed);
        // Exact scan over the staging tier (fresh upserts/backfills the
        // graph has not converged yet). Both tiers merge below — never
        // a fallback chain between tiers (a miss in one is "not yet
        // drained", never "absent").
        let staged = common_core::sync::lock(&self.fragment_staged).scan(embedding, k);
        if pairs.is_empty() && staged.is_empty() {
            return Ok(None);
        }
        // Snapshot the maps (brief clones, no conn held) — the live fetch
        // verifies every hit against these hashes, so a concurrent
        // rebuild can only cause drops (fallback), never wrong hits.
        // Lock order stays `staged → map → conn`.
        let (keys, hashes) = {
            let map = common_core::sync::lock(&self.fragment_hnsw_map);
            (map.keys().to_vec(), map.hashes().to_vec())
        };
        let mut wanted: Vec<(usize, f32)> = Vec::with_capacity(pairs.len());
        for (d_id, dist) in pairs {
            if keys.get(d_id).is_some() && hashes.get(d_id).is_some() {
                wanted.push((d_id, dist));
            }
        }
        // Filtered queries confine staged hits to the live allow-list
        // (positions translate through the main map — the list is live
        // SQL, never memtable-derived). Unfiltered queries rely on the
        // fetch-verify below (purged ids miss the fetch and drop).
        let allowed_ids: Option<std::collections::HashSet<&str>> = allowed.as_ref().map(|list| {
            list.iter()
                .filter_map(|d_id| keys.get(*d_id).map(String::as_str))
                .collect()
        });
        let mut staged_kept: Vec<(String, f32, [u8; 32])> = Vec::with_capacity(staged.len());
        for (id, dist, hash) in staged {
            if let Some(set) = &allowed_ids {
                if !set.contains(id.as_str()) {
                    continue;
                }
            }
            staged_kept.push((id, dist, hash));
        }
        if wanted.is_empty() && staged_kept.is_empty() {
            return Ok(None);
        }
        let mut ids: Vec<String> = wanted.iter().map(|(d_id, _)| keys[*d_id].clone()).collect();
        for (id, ..) in &staged_kept {
            if !ids.iter().any(|known| known == id) {
                ids.push(id.clone());
            }
        }
        let live: std::collections::HashMap<String, (String, Vec<u8>)> = self
            .docs
            .sqlite_store()
            .with_conn(|conn| {
                fluent_db::query::query_rows_in_chunks(
                    conn,
                    "SELECT id, file_id, embedding_q8 FROM fragments WHERE id",
                    "",
                    &ids,
                    500,
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            (row.get::<_, String>(1)?, row.get::<_, Vec<u8>>(2)?),
                        ))
                    },
                )
            })
            .map_err(VectorDbError::from)?
            .into_iter()
            .collect();
        // Verify (drop stale/purged); graph dups keep the best distance,
        // staged hits always win their id (the memtable holds the latest
        // write; the graph may hold a superseded point). Deterministic
        // order, truncate.
        let mut best: HashMap<&str, (f32, &str, &str)> = HashMap::new();
        for (d_id, dist) in &wanted {
            let id = keys[*d_id].as_str();
            let Some((file_id, blob)) = live.get(id) else {
                continue;
            };
            if common_core::hash::blake3_hash(blob) != hashes[*d_id] {
                continue;
            }
            best.entry(id)
                .and_modify(|slot| {
                    if *dist < slot.0 {
                        *slot = (*dist, file_id.as_str(), id);
                    }
                })
                .or_insert((*dist, file_id.as_str(), id));
        }
        for (id, dist, staged_hash) in &staged_kept {
            let id_str = id.as_str();
            let Some((file_id, blob)) = live.get(id_str) else {
                continue; // purged since staging: never surface
            };
            if *staged_hash != common_core::hash::blake3_hash(blob) {
                continue; // superseded since staging: never surface
            }
            best.insert(id_str, (*dist, file_id.as_str(), id_str));
        }
        if best.len() < limit {
            return Ok(None);
        }
        let mut ranked: Vec<(f32, &str, &str)> = best.into_values().collect();
        ranked.sort_by(|a, b| {
            a.0.partial_cmp(&b.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.2.cmp(b.2))
        });
        ranked.truncate(limit);
        Ok(Some(
            ranked
                .into_iter()
                .map(|(dist, file_id, id)| ScoredFragment {
                    file_id: file_id.to_string(),
                    id: id.to_string(),
                    score: f64::from(vector::distance_to_similarity(dist)),
                })
                .collect(),
        ))
    }

    /// Raw traversal pairs (test seam): positions + distances with no
    /// map resolve. Compares save/load position stability.
    #[cfg(test)]
    pub(crate) fn fragment_ann_raw_pairs(
        &self,
        embedding: &[f32],
        k: usize,
        ef: usize,
    ) -> Vec<(usize, f32)> {
        self.fragment_hnsw
            .search_filtered_with_ef(embedding, k, ef, None)
    }

    /// Probe depth for the fragment ANN read: the requested limit plus
    /// headroom for verify-dropped stale points. The factor is
    /// uncalibrated (M8.2); the control group (no-drift queries) must
    /// show zero fallbacks at any candidate factor, and the shortfall
    /// rate decides the factor — never golden movement.
    pub(crate) const fn ann_probe_depth(limit: usize) -> usize {
        limit * 2 + 10
    }

    /// Translate a [`FragmentFilter`] into HNSW positions. `None` means
    /// unfiltered (no allow-list needed); `Some` is exact — purged rows
    /// cannot appear because the list is live SQL.
    fn fragment_allow_list(
        &self,
        filter: &FragmentFilter,
    ) -> Result<Option<Vec<usize>>, VectorDbError> {
        if filter.file_ids.is_none()
            && filter.group_ids.is_empty()
            && filter.symbol_names.is_empty()
            && filter.symbol_types.is_empty()
            && filter.modified_after.is_none()
            && filter.modified_before.is_none()
        {
            return Ok(None);
        }
        let mut sql = String::from(
            "SELECT f.id FROM fragments f \
             LEFT JOIN files fl ON fl.id = f.file_id \
             WHERE 1 = 1",
        );
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        let mut param = 1;
        append_fragment_filter(&mut sql, &mut values, filter, &mut param);
        let ids: Vec<String> = self
            .docs
            .sqlite_store()
            .with_conn(|conn| {
                fluent_db::query::query_rows_from_iter(conn, &sql, values, |row| {
                    row.get::<_, String>(0)
                })
            })
            .map_err(VectorDbError::from)?;
        let map = common_core::sync::lock(&self.fragment_hnsw_map);
        Ok(Some(ids.iter().filter_map(|id| map.lookup(id)).collect()))
    }

    /// Insert one fragment vector: stage it (µs, lock-free — the
    /// staged guard is the only lock taken, so the upsert hot path
    /// never waits for a drain, rebuild, or another insert) and let
    /// the graph bulk tier converge later. At cap, mini-drain through
    /// the direct graph insert instead of evicting. Serialized only
    /// where it must be (the overflow path takes the write lock for
    /// its graph+map pair). Readers stay lock-free: verify-by-hash
    /// covers any race, and dimension mismatches are skipped +
    /// counted, never poison.
    pub(crate) fn fragment_hnsw_insert(&self, id: &str, embedding: &[f32], q8_blob: &[u8]) {
        if embedding.is_empty() {
            return;
        }
        // Dims gate on atomics only (advisory under concurrency — the
        // per-row guards in the staged scan and the re-check inside
        // the direct insert are the enforcement).
        let dims = self.fragment_hnsw.dims();
        if dims != 0 && dims != embedding.len() {
            self.fragment_hnsw_skips
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return;
        }
        let hash = common_core::hash::blake3_hash(q8_blob);
        match common_core::sync::lock(&self.fragment_staged).stage(
            id.to_string(),
            embedding.to_vec(),
            hash,
        ) {
            Ok(()) => {}
            Err(MemtableFull) => self.fragment_hnsw_insert_direct(id, embedding, hash),
        }
    }

    /// Direct graph insert: the cap-overflow mini-drain and the drain's
    /// per-point commit step. Acquires `fragment_hnsw_write` for the
    /// graph+map pair (brief — never held across points by callers);
    /// re-checks the dims gate inside, since the advisory upsert gate
    /// may have raced a rotation.
    fn fragment_hnsw_insert_direct(&self, id: &str, embedding: &[f32], hash: [u8; 32]) {
        let _write = common_core::sync::lock(&self.fragment_hnsw_write);
        let dims = self.fragment_hnsw.dims();
        if dims != 0 && dims != embedding.len() {
            self.fragment_hnsw_skips
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return;
        }
        let expected = self.fragment_hnsw.len();
        let assigned = self.fragment_hnsw.insert(expected as i64, embedding);
        debug_assert_eq!(assigned, expected);
        let mut map = common_core::sync::lock(&self.fragment_hnsw_map);
        if assigned != map.len() {
            return;
        }
        let placed = map.insert(id.to_string(), hash);
        debug_assert_eq!(placed, assigned);
    }

    /// Default per-wave drain budget (provisional until the M8 drain
    /// throughput measurement sizes it; the bound is wall-clock so slow
    /// profiles degrade gracefully instead of overrunning sync).
    pub const DEFAULT_DRAIN_BUDGET: std::time::Duration = std::time::Duration::from_secs(5);

    /// Time-boxed drain: move staged entries (oldest-first) into the
    /// graph until `budget` elapses or staging empties. Safe to run on
    /// a background thread: upserts stage lock-free and readers merge
    /// lock-free, so neither ever waits for a drain wave; each graph
    /// point commits under the write lock one pair at a time (never
    /// held across points). Each entry verifies against live SQL
    /// before graphing (purged or superseded rows discard instead);
    /// foreign-dims entries count as skips (same doctrine as the
    /// insert gate). Commit is per-point retire-then-graph: an entry
    /// leaves staging iff unchanged since the snapshot, so rows
    /// upserted mid-drain are never disturbed — and a kill between
    /// retire and insert can only strand a row in SQL (served exact,
    /// reconverged by the next rebuild), never lose or duplicate it.
    /// A zero budget drains nothing. Returns the consumed count
    /// (graphed + discarded). Idempotent: an empty memtable drains zero.
    pub fn drain_fragment_staged(
        &self,
        budget: std::time::Duration,
    ) -> Result<usize, VectorDbError> {
        let deadline = std::time::Instant::now() + budget;
        // Snapshot under the staged guard only — no write lock held
        // across the loop, so concurrent stages proceed freely.
        let staged = common_core::sync::lock(&self.fragment_staged).snapshot();
        if staged.is_empty() {
            return Ok(0);
        }
        // Live bytes for verify-before-graph (one chunked fetch, no
        // locks held — purged ids miss and discard, same purge-safety
        // as the merge).
        let live: std::collections::HashMap<String, Vec<u8>> = self
            .docs
            .sqlite_store()
            .with_conn(|conn| {
                let ids: Vec<String> = staged.iter().map(|(id, _, _)| id.clone()).collect();
                fluent_db::query::query_rows_in_chunks(
                    conn,
                    "SELECT id, embedding_q8 FROM fragments WHERE id",
                    "",
                    &ids,
                    500,
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?)),
                )
            })
            .map_err(VectorDbError::from)?
            .into_iter()
            .collect();
        let mut consumed = 0_usize;
        for (id, vector, hash) in staged {
            if std::time::Instant::now() >= deadline {
                break; // leftovers stay staged, in order, for the next wave
            }
            // Retire-first commit (see doc above): skip entries the
            // snapshot no longer describes.
            let retired = common_core::sync::lock(&self.fragment_staged)
                .retire_if_unchanged(&[(id.clone(), hash)]);
            if retired == 0 {
                continue;
            }
            // Single-dims domain (insert-gate doctrine): foreign dims
            // count as skips and consume (never retried forever).
            let dims = self.fragment_hnsw.dims();
            if dims != 0 && dims != vector.len() {
                self.fragment_hnsw_skips
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                consumed += 1;
                continue;
            }
            let Some(blob) = live.get(&id) else {
                consumed += 1; // purged since staging: discard
                continue;
            };
            if hash != common_core::hash::blake3_hash(blob) {
                consumed += 1; // superseded since staging: discard
                continue;
            }
            self.fragment_hnsw_insert_direct(&id, &vector, hash);
            consumed += 1;
        }
        Ok(consumed)
    }

    /// Persist the fragment HNSW beside the DB (`{db}.frag-hnsw/`):
    /// H-56 graph dump plus our manifest. Returns the point count
    /// (0 = nothing to save). Save failures are the caller's to
    /// surface — the in-memory graph keeps serving this process.
    pub(crate) fn save_fragment_hnsw_to(
        &self,
        dir: &std::path::Path,
    ) -> Result<usize, VectorDbError> {
        if !self.fragment_hnsw.is_built() || self.fragment_hnsw.is_empty() {
            return Ok(0);
        }
        std::fs::create_dir_all(dir)
            .map_err(|error| VectorDbError::Serialization(error.to_string()))?;
        let saved = self
            .fragment_hnsw
            .save(dir, "index")
            .map_err(|error| VectorDbError::Serialization(error.to_string()))?;
        let map = common_core::sync::lock(&self.fragment_hnsw_map);
        let mut sorted = map.keys().to_vec();
        sorted.sort();
        let manifest = FragmentHnswManifest {
            dims: self.fragment_hnsw.dims(),
            embedded_count: self.embedded_fragment_count()?,
            graph_len: saved.len,
            corpus_fp: common_core::hash::blake3_hex(sorted.join("\0").as_bytes()),
            keys: map.keys().to_vec(),
            // Single-hash encoding: the stored digests ARE blake3(q8
            // bytes), hex-encoded verbatim (never re-hashed — the
            // verifier compares blake3(live bytes) directly).
            hashes: map
                .hashes()
                .iter()
                .map(|hash| common_core::hash::hex_encode(hash.as_slice()))
                .collect(),
            basename: saved.basename,
        };
        std::fs::write(
            dir.join("manifest.json"),
            serde_json::to_string_pretty(&manifest)
                .map_err(|error| VectorDbError::Serialization(error.to_string()))?,
        )
        .map_err(|error| VectorDbError::Serialization(error.to_string()))?;
        Ok(saved.len)
    }

    /// Reload a persisted fragment HNSW: validate the manifest against
    /// live rows (count + corpus fingerprint + dims + a 16-point hash
    /// verify-sample), install the graph in place, restore the identity
    /// maps. Anything stale, foreign, or corrupt refuses with `Ok(false)`
    /// — the caller rebuilds. `Ok(true)` means the index serves immediately.
    pub(crate) fn load_fragment_hnsw_from(
        &self,
        dir: &std::path::Path,
    ) -> Result<bool, VectorDbError> {
        let Ok(raw) = std::fs::read_to_string(dir.join("manifest.json")) else {
            return Ok(false);
        };
        let Ok(manifest) = serde_json::from_str::<FragmentHnswManifest>(&raw) else {
            return Ok(false);
        };
        if manifest.keys.len() != manifest.hashes.len() {
            return Ok(false);
        }
        if self.embedded_fragment_count()? != manifest.embedded_count {
            return Ok(false);
        }
        // Corpus fingerprint over sorted live ids: order-independent,
        // so add/delete drift refuses even at equal counts.
        let mut live: Vec<String> = self.docs.sqlite_store().query_rows(
            "SELECT id FROM fragments WHERE embedding IS NOT NULL OR embedding_q8 IS NOT NULL",
            &[],
            |row| row.get::<_, String>(0),
        )?;
        live.sort();
        if common_core::hash::blake3_hex(live.join("\0").as_bytes()) != manifest.corpus_fp {
            return Ok(false);
        }
        let expected = search_vector::hnsw::HnswMeta::new(
            manifest.dims,
            search_vector::hnsw::HnswParams::default(),
        );
        // Decode everything validatable before touching the graph: a
        // refusal after install would leave a husk behind.
        let hashes: Option<Vec<[u8; 32]>> = manifest
            .hashes
            .iter()
            .map(|hex| {
                let bytes = (0..hex.len())
                    .step_by(2)
                    .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
                    .collect::<Result<Vec<u8>, _>>()
                    .ok()?;
                bytes.try_into().ok()
            })
            .collect();
        let Some(hashes) = hashes else {
            return Ok(false);
        };
        if hashes.len() != manifest.keys.len() {
            return Ok(false);
        }
        // Verify-sample before installing: the first entries' stored
        // digests must match live bytes. Refuses stale or poisoned
        // dumps (post-save rewrites, legacy double-hashed manifests)
        // that count + fingerprint + dims all miss — the caller
        // rebuilds, so a refusal converges instead of silently
        // degrading to exact fallback forever.
        {
            let sample: Vec<String> = manifest.keys.iter().take(16).cloned().collect();
            let live: std::collections::HashMap<String, Vec<u8>> = self
                .docs
                .sqlite_store()
                .with_conn(|conn| {
                    fluent_db::query::query_rows_from_iter(
                        conn,
                        &format!(
                            "SELECT id, embedding_q8 FROM fragments WHERE id IN ({})",
                            fluent_db::sqlite::in_clause_or_null(sample.len())
                        ),
                        sample,
                        |row| Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?)),
                    )
                })
                .map_err(VectorDbError::from)?
                .into_iter()
                .collect();
            for (key, hash) in manifest.keys.iter().zip(hashes.iter()).take(16) {
                let Some(blob) = live.get(key) else {
                    return Ok(false);
                };
                if common_core::hash::blake3_hash(blob) != *hash {
                    return Ok(false);
                }
            }
        }
        let Ok(loaded) = self
            .fragment_hnsw
            .load_from_dump(dir, &manifest.basename, &expected)
        else {
            return Ok(false);
        };
        let _write = common_core::sync::lock(&self.fragment_hnsw_write);
        if loaded != manifest.graph_len || loaded != manifest.keys.len() {
            // Graph installed but maps disagree — leave maps empty so
            // every hit verify-drops to the exact fallback, and mark
            // skips so ensure rebuilds instead of serving the husk.
            let mut map = common_core::sync::lock(&self.fragment_hnsw_map);
            map.clear();
            self.fragment_hnsw_skips
                .store(1, std::sync::atomic::Ordering::Relaxed);
            return Ok(false);
        }
        let mut map = common_core::sync::lock(&self.fragment_hnsw_map);
        if !map.restore(manifest.keys, hashes) {
            // Unreachable (lengths pre-validated above) — husk handling
            // mirrors the graph/map-disagree arm: never serve partials.
            map.clear();
            self.fragment_hnsw_skips
                .store(1, std::sync::atomic::Ordering::Relaxed);
            return Ok(false);
        }
        self.fragment_hnsw_skips
            .store(0, std::sync::atomic::Ordering::Relaxed);
        Ok(true)
    }

    /// Rebuild the fragment HNSW from all stored q8 vectors.
    /// Migration + compaction in one foreground pass; slow at scale,
    /// so call once per DB, then incremental inserts keep it converged.
    pub fn rebuild_fragment_hnsw(&self) -> Result<usize, VectorDbError> {
        let rows: Vec<(String, Vec<u8>)> = self
            .docs
            .sqlite_store()
            .query_rows(
                "SELECT id, embedding_q8 FROM fragments WHERE embedding_q8 IS NOT NULL ORDER BY rowid",
                &[],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?)),
            )
            .map_err(VectorDbError::from)?;
        let _write = common_core::sync::lock(&self.fragment_hnsw_write);
        // Snapshot staging first: entries upserted concurrently with
        // this rebuild are post-commit (already in the SQL rows above
        // or arriving after) and must survive convergence — only the
        // unchanged snapshot retires at the end.
        let staged_before: Vec<(String, [u8; 32])> = common_core::sync::lock(&self.fragment_staged)
            .snapshot()
            .into_iter()
            .map(|(id, _, hash)| (id, hash))
            .collect();
        // Decode outside the graph: corrupt rows never reach the index
        // (callers skip them the same way the exact path does). The
        // index holds exactly one dims (first decoded wins); the rest
        // are counted as skips, which disables ANN serving until the
        // corpus is homogeneous again.
        let mut decoded: Vec<(String, Vec<f32>, [u8; 32])> = Vec::with_capacity(rows.len());
        let mut dims = 0_usize;
        let mut skipped = 0_usize;
        for (id, blob) in &rows {
            if let Some(quantized) = vector::quantized_from_bytes(blob) {
                let vec = quantized.to_f32();
                if dims == 0 {
                    dims = vec.len();
                }
                if vec.len() != dims {
                    skipped += 1;
                    continue;
                }
                decoded.push((id.clone(), vec, common_core::hash::blake3_hash(blob)));
            }
        }
        let blobs: Vec<(i64, Vec<u8>)> = decoded
            .iter()
            .enumerate()
            .map(|(d, (_, vec, _))| (d as i64, vector::vec_to_bytes(vec)))
            .collect();
        let examined = self
            .fragment_hnsw
            .rebuild_from(blobs.into_iter(), |bytes| Some(vector::bytes_to_vec(bytes)))
            .map_err(VectorDbError::from)?;
        let mut map = common_core::sync::lock(&self.fragment_hnsw_map);
        map.clear();
        for (id, _, hash) in decoded {
            map.insert(id, hash);
        }
        // Converged: every staged entry is post-commit, so the rebuilt
        // store already holds it — retire the unchanged snapshot
        // (concurrent upserts during this rebuild keep their entries
        // for the next wave instead of being cleared).
        common_core::sync::lock(&self.fragment_staged).retire_if_unchanged(&staged_before);
        self.fragment_hnsw_skips
            .store(skipped, std::sync::atomic::Ordering::Relaxed);
        Ok(examined)
    }

    /// Ranked vector recall (P6: quantized-first brute-force cosine KNN
    /// with an FP32 fallback for legacy rows; HNSW wiring rides with the P6
    /// calibration). Dimension mismatches and corrupt rows are skipped;
    /// recall assigns 1-based ranks.
    pub fn search_vector_fragments_exact(
        &self,
        embedding: &[f32],
        limit: usize,
        filter: &FragmentFilter,
    ) -> Result<Vec<ScoredFragment>, VectorDbError> {
        let mut sql = String::from(
            "SELECT f.id, f.file_id, f.embedding, f.embedding_q8 FROM fragments f \
             LEFT JOIN files fl ON fl.id = f.file_id \
             WHERE (f.embedding IS NOT NULL OR f.embedding_q8 IS NOT NULL)",
        );
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        let mut param = 1;
        append_fragment_filter(&mut sql, &mut values, filter, &mut param);
        let rows: Vec<FragmentVectorRow> = self
            .docs
            .sqlite_store()
            .with_conn(|conn| {
                fluent_db::query::query_rows_from_iter(conn, &sql, values, |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })
            })
            .map_err(VectorDbError::from)?;
        // Shared vector tail (G-1.vecmath + G-1.topk): quantized-first
        // decode (corrupt rows skipped, legacy FP32 re-quantized on the
        // fly), q8 KNN, distance mapped back to similarity. Order ties fall
        // back to rowid (stable sort); the id tie-break lives in RRF.
        let query = vector::QuantizedEmbedding::from_f32(embedding);
        let decoded: Vec<(String, String, vector::QuantizedEmbedding)> = rows
            .into_iter()
            .filter_map(|(id, file_id, fp32_blob, q8_blob)| {
                let quantized = q8_blob
                    .as_deref()
                    .and_then(vector::quantized_from_bytes)
                    .or_else(|| {
                        fp32_blob
                            .as_deref()
                            .map(vector::bytes_to_vec)
                            .filter(|vec| vec.len() == embedding.len())
                            .map(|vec| vector::QuantizedEmbedding::from_f32(&vec))
                    })?;
                Some((id, file_id, quantized))
            })
            .collect();
        let files: HashMap<&str, &str> = decoded
            .iter()
            .map(|(id, file_id, _)| (id.as_str(), file_id.as_str()))
            .collect();
        Ok(vector::knn_brute_force_q8(
            &query,
            decoded.iter().map(|(id, _, vec)| (id.as_str(), vec)),
            limit,
        )
        .into_iter()
        .map(|(id, distance)| ScoredFragment {
            file_id: files.get(id).unwrap_or(&"").to_string(),
            id: id.to_string(),
            score: f64::from(vector::distance_to_similarity(distance)),
        })
        .collect())
    }

    /// All rows for an entity: the major plus its group minors.
    pub fn fragments_for_entity(&self, entity_id: &str) -> Result<Vec<FragmentRow>, VectorDbError> {
        self.docs
            .sqlite_store()
            .query_rows(
                "SELECT id, grp, file_id, range_json, content_kind, content_text,
                        symbol_type, symbol_name, scope, signature, doc, modifiers,
                        heading, heading_level
                 FROM fragments WHERE id = ?1 OR grp = ?2 ORDER BY id",
                params![entity_id, entity_id],
                FragmentRow::from_row,
            )
            .map_err(VectorDbError::from)
    }

    /// Fragment ids carrying any of the given lemmas (stable rowid order).
    /// Fragment ids carrying any listed lemma, most discriminative
    /// matches first. `fragment_lemmas` rows are unique per
    /// `(fragment_id, lemma)`, so each fragment scores the sum of its
    /// matched lemmas' inverse document frequencies: a fragment
    /// matching the whole query still outranks partial matches, while
    /// a rare-term singleton (`acyclic`: 2 docs) now outranks a
    /// ubiquitous-term singleton (`graph`: 300 docs) instead of tying
    /// and falling back to path order. Ties still break on
    /// content-stable keys, never ingest order.
    pub fn fragments_for_lemmas(
        &self,
        lemmas: &[String],
        limit: usize,
    ) -> Result<Vec<String>, VectorDbError> {
        if lemmas.is_empty() {
            return Ok(Vec::new());
        }
        let weights = self.lemma_idf_weights(lemmas)?;
        if weights.is_empty() {
            return Ok(Vec::new());
        }
        // One CASE arm per lemma: the group's score is the IDF sum of
        // its matched lemmas. Rounded so float accumulation order can
        // never split an exact tie into a nondeterministic order.
        let mut case = String::from("CASE d.lemma");
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        for (lemma, weight) in &weights {
            let _ = write!(
                case,
                " WHEN ?{} THEN ?{}",
                values.len() + 1,
                values.len() + 2
            );
            values.push(rusqlite::types::Value::Text(lemma.clone()));
            values.push(rusqlite::types::Value::Real(*weight));
        }
        case.push_str(" ELSE 0.0 END");
        let in_list: Vec<String> = (0..weights.len())
            .map(|i| format!("?{}", values.len() + i + 1))
            .collect();
        for (lemma, _) in &weights {
            values.push(rusqlite::types::Value::Text(lemma.clone()));
        }
        values.push(rusqlite::types::Value::Integer(limit as i64));
        // `fragment_lemmas` is WITHOUT ROWID; ties break on
        // content-stable keys, never ingest order: parallel waves
        // insert in unstable order, so rowids must not leak into
        // ranks (same rule as the FTS route).
        let sql = format!(
            "SELECT f.id FROM fragments f \
             JOIN fragment_lemmas l ON l.fragment_rowid = f.rowid \
             JOIN lemma_terms d ON d.id = l.lemma_id \
             JOIN files fl ON fl.id = f.file_id \
             WHERE d.lemma IN ({}) \
             GROUP BY f.id, f.rowid ORDER BY ROUND(SUM({case}), 6) DESC, fl.relative_path ASC, f.range_json ASC, f.id ASC LIMIT ?{}",
            in_list.join(","),
            values.len()
        );
        self.docs
            .sqlite_store()
            .with_conn(|conn| {
                fluent_db::query::query_rows_from_iter(conn, &sql, values, |row| row.get(0))
            })
            .map_err(VectorDbError::from)
    }

    /// Inverse document frequency per lemma: `ln(corpus / docs)`, over
    /// the fragments actually carrying the term. Lemmas matching
    /// nothing score nothing and are dropped, so callers only pay for
    /// terms that discriminate.
    fn lemma_idf_weights(&self, lemmas: &[String]) -> Result<Vec<(String, f64)>, VectorDbError> {
        let placeholders: Vec<String> = (0..lemmas.len()).map(|i| format!("?{}", i + 1)).collect();
        let values: Vec<rusqlite::types::Value> = lemmas
            .iter()
            .map(|l| rusqlite::types::Value::Text(l.clone()))
            .collect();
        let sql = format!(
            "SELECT d.lemma, COUNT(DISTINCT l.fragment_rowid) FROM lemma_terms d \
             LEFT JOIN fragment_lemmas l ON l.lemma_id = d.id \
             WHERE d.lemma IN ({}) GROUP BY d.lemma",
            placeholders.join(",")
        );
        let freqs: Vec<(String, i64)> = self
            .docs
            .sqlite_store()
            .with_conn(|conn| {
                fluent_db::query::query_rows_from_iter(conn, &sql, values, |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
            })
            .map_err(VectorDbError::from)?;
        let total: i64 = self
            .docs
            .sqlite_store()
            .query_row("SELECT COUNT(*) FROM fragments", &[], |row| row.get(0))
            .map_err(VectorDbError::from)?
            .unwrap_or(0);
        let mut weights: Vec<(String, f64)> = freqs
            .into_iter()
            .filter(|(_, docs)| *docs > 0)
            .map(|(lemma, docs)| {
                let idf = (total.max(1) as f64 / docs as f64).ln();
                (lemma, idf)
            })
            .collect();
        weights.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(weights)
    }

    /// Major entity ids for a file (major = `grp = id`, or ungrouped).
    /// Diagnostic + adapter input for entity listing.
    pub fn entity_ids_for_file(&self, file_id: &str) -> Result<Vec<String>, VectorDbError> {
        self.docs
            .sqlite_store()
            .query_rows(
                "SELECT id FROM fragments WHERE file_id = ?1 \
                 AND (grp = id OR grp IS NULL OR grp = '') ORDER BY rowid",
                params![file_id],
                |row| row.get(0),
            )
            .map_err(VectorDbError::from)
    }

    /// Distinct non-empty group ids for files (diagnostic: group collapse).
    pub fn group_ids_for_files(&self, file_ids: &[String]) -> Result<Vec<String>, VectorDbError> {
        if file_ids.is_empty() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "SELECT DISTINCT grp FROM fragments WHERE file_id IN ({}) \
             AND grp IS NOT NULL AND grp != '' ORDER BY grp",
            fluent_db::sqlite::in_clause_or_null(file_ids.len())
        );
        let values: Vec<rusqlite::types::Value> = file_ids
            .iter()
            .map(|id| rusqlite::types::Value::Text(id.clone()))
            .collect();
        self.docs
            .sqlite_store()
            .with_conn(|conn| {
                fluent_db::query::query_rows_from_iter(conn, &sql, values, |row| row.get(0))
            })
            .map_err(VectorDbError::from)
    }
}
