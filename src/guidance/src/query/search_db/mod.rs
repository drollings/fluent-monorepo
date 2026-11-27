//! Guidance search database: the P1 fragment/capability/summary/answer/graph
//! schema and its methods, composed with the generic node-document store.
//!
//! `GuidanceSearchDb` owns a shared [`VectorDocStore`]
//! (generic `nodes` tables) and layers the guidance extension tables on the
//! same `SqliteStore` handle, so on-disk `.db` files stay byte-identical
//! with the pre-split layout. Moved verbatim from `search-vector` (same SQL,
//! same behavior); only the home changed, per the shared-crate domain rule.

pub mod answers;
pub mod capabilities;
pub mod concepts;
pub mod embedding_status;
pub mod files;
pub mod fragments;
pub mod graph_rows;
pub mod phrases;
pub(crate) mod schema;
pub mod summaries;
pub mod symbols;

pub use answers::AnswerCacheRecord;
pub use capabilities::{
    build_capability_fts_match, CapabilityLemma, CapabilityRecord, ProjectCard, ScoredCapability,
    CAPABILITY_SCHEMA_VERSION,
};
pub use concepts::ConceptVectorRow;
pub use embedding_status::EmbeddingStatusRecord;
pub use fragments::{
    build_fts_match, build_fts_match_and, FileRecord, FragmentFilter, FragmentFreshness,
    FragmentLemma, FragmentRecord, FragmentRow, ScoredFragment, SymbolRecord, FTS_COLUMN_WEIGHTS,
};
pub use graph_rows::{GraphEdgeRow, GraphSymbolRow};
pub use phrases::PhraseRecord;
pub use search_vector::vector_store::{SearchResult, VectorDbError, VectorDocStore};
pub use summaries::{build_summary_fts_match, SummaryRecord};

use std::path::Path;

/// Cold-start dir for a file DB's fragment HNSW (`{db}.frag-hnsw/`).
/// Self-locating (no shared dir, no collisions); a DB copied without
/// its sidecar fails validation and rebuilds.
fn fragment_hnsw_dump_dir(db_path: &Path) -> std::path::PathBuf {
    let mut dir = db_path.as_os_str().to_owned();
    dir.push(".frag-hnsw");
    std::path::PathBuf::from(dir)
}

/// Full hybrid search engine for guidance: generic node documents plus the
/// P1 fragment index (FTS5 + vectors + lemmas) that the hybrid recall path
/// queries. The generic surface delegates to the shared [`VectorDocStore`].
pub struct GuidanceSearchDb {
    docs: VectorDocStore,
    /// Fragment vector ANN (H-59): cosine HNSW over dequantized fragment
    /// embeddings. The graph holds positions (`d_id`); fragment identity
    /// lives in the parallel maps below (`HnswIndex`'s own i64 map is
    /// unused for fragments — positions are the node ids). Reads are
    /// lock-free through the index seqlock; mutations serialize on
    /// `fragment_hnsw_write`. Stale points (re-ingest duplicates,
    /// purged rows) can never surface: every hit is verified by content
    /// hash against live bytes, with exact brute-force fallback.
    fragment_hnsw: search_vector::hnsw::HnswIndex,
    /// `d_id` → fragment TEXT id + content hash, plus the reverse map.
    /// One mutex so the three vectors swap atomically. The maps live in
    /// the shared [`search_vector::key_index::KeyIndex`] triple; the
    /// position contract (traversed `d_id` IS the key) is unchanged.
    fragment_hnsw_map: std::sync::Mutex<search_vector::key_index::KeyIndex<String>>,
    /// Synchronous upsert staging (LSM memtable): fresh vectors land
    /// here in microseconds; the graph is the bulk tier fed by the
    /// bounded drain and rebuilds. Reads merge both tiers with
    /// staged-wins precedence. Process-local by design — never
    /// persisted; convergence retires entries generation-checked,
    /// so concurrent upserts are never disturbed.
    /// Lock order: readers take `staged → map → conn` (never nested —
    /// each guard drops before the next); writers take
    /// `fragment_hnsw_write` for graph+map pairs only. Staging takes
    /// just the staged guard. No path takes a guard while holding
    /// another in the reverse order.
    fragment_staged: std::sync::Mutex<fragments::StagedMemtable>,
    /// Serializes graph+map pairs (overflow inserts, per-point drain
    /// commits, rebuild swaps) — held briefly, never across a drain
    /// loop or a staging call. Readers never take it; staging takes
    /// only the staged guard.
    fragment_hnsw_write: std::sync::Mutex<()>,
    /// Insert-time dimension skips since the last rebuild. The graph
    /// holds exactly one dims (first-wins); rows that don't match are
    /// skipped, and ANY skip disables ANN serving (exact brute force
    /// covers mixed corpora per-row, as before). Rebuild resets the
    /// count — a completed embedder rotation self-heals on the next
    /// ensure. Production is homogeneous (generation-gated rotation
    /// wipes + re-ingests), so this only fires on drift.
    fragment_hnsw_skips: std::sync::atomic::AtomicUsize,
    /// Cold-start dir for the fragment HNSW (`{db}.frag-hnsw/`):
    /// the H-56 graph dump plus our manifest. `None` for in-memory
    /// DBs (no durable path). Set once at open, never mutated.
    fragment_hnsw_dir: Option<std::path::PathBuf>,
}

impl GuidanceSearchDb {
    pub fn open(path: &Path) -> Result<Self, VectorDbError> {
        let docs = VectorDocStore::open(path)?;
        schema::init_guidance_schema(docs.sqlite_store())?;
        Ok(Self {
            docs,
            fragment_hnsw: search_vector::hnsw::HnswIndex::new(),
            fragment_hnsw_map: std::sync::Mutex::new(search_vector::key_index::KeyIndex::new()),
            fragment_staged: std::sync::Mutex::new(fragments::StagedMemtable::new()),
            fragment_hnsw_write: std::sync::Mutex::new(()),
            fragment_hnsw_skips: std::sync::atomic::AtomicUsize::new(0),
            fragment_hnsw_dir: Some(fragment_hnsw_dump_dir(path)),
        })
    }

    pub fn open_in_memory() -> Result<Self, VectorDbError> {
        let docs = VectorDocStore::open_in_memory()?;
        schema::init_guidance_schema(docs.sqlite_store())?;
        Ok(Self {
            docs,
            fragment_hnsw: search_vector::hnsw::HnswIndex::new(),
            fragment_hnsw_map: std::sync::Mutex::new(search_vector::key_index::KeyIndex::new()),
            fragment_staged: std::sync::Mutex::new(fragments::StagedMemtable::new()),
            fragment_hnsw_write: std::sync::Mutex::new(()),
            fragment_hnsw_skips: std::sync::atomic::AtomicUsize::new(0),
            fragment_hnsw_dir: None,
        })
    }

    /// The shared connection handle (also hosts the generic node tables).
    #[must_use]
    pub fn sqlite_store(&self) -> &fluent_db::store::SqliteStore {
        self.docs.sqlite_store()
    }

    pub fn insert_node(
        &self,
        name: &str,
        source: &str,
        signature: Option<&str>,
        comment: Option<&str>,
        module: &str,
        language: &str,
        embedding: Option<&[f32]>,
    ) -> Result<i64, VectorDbError> {
        self.docs.insert_node(
            name, source, signature, comment, module, language, embedding,
        )
    }

    /// Rebuild the HNSW index from all embedded nodes in the database.
    pub fn rebuild_hnsw(&self) -> Result<usize, VectorDbError> {
        self.docs.rebuild_hnsw()
    }

    pub fn vector_search(
        &self,
        query_vec: &[f32],
        k: usize,
    ) -> Result<Vec<SearchResult>, VectorDbError> {
        self.docs.vector_search(query_vec, k)
    }

    pub fn keyword_search(&self, query: &str) -> Result<Vec<SearchResult>, VectorDbError> {
        self.docs.keyword_search(query)
    }

    pub fn hybrid_search(
        &self,
        query: &str,
        query_vec: Option<&[f32]>,
        k: usize,
    ) -> Result<Vec<SearchResult>, VectorDbError> {
        self.docs.hybrid_search(query, query_vec, k)
    }

    pub fn get_node_count(&self) -> Result<i64, VectorDbError> {
        self.docs.get_node_count()
    }

    pub fn get_embedding_count(&self) -> Result<i64, VectorDbError> {
        self.docs.get_embedding_count()
    }

    /// Check if the HNSW index is built.
    pub fn has_hnsw(&self) -> bool {
        self.docs.has_hnsw()
    }

    /// Get the number of points in the HNSW index.
    pub fn hnsw_len(&self) -> usize {
        self.docs.hnsw_len()
    }

    /// Whether the fragment vector HNSW has been built.
    pub fn has_fragment_hnsw(&self) -> bool {
        self.fragment_hnsw.is_built()
    }

    /// Points in the fragment vector HNSW (includes stale duplicates
    /// awaiting verify-drop or compaction; live count is the SQL truth).
    pub fn fragment_hnsw_len(&self) -> usize {
        self.fragment_hnsw.len()
    }

    /// Entries in the synchronous upsert staging (process-local; the
    /// ANN merge tier, not the graph). Test observability until the
    /// drain (which consumes staging in production code) lands.
    #[cfg(test)]
    pub(crate) fn fragment_staged_len(&self) -> usize {
        common_core::sync::lock(&self.fragment_staged).len()
    }

    /// One-time migration: build the fragment HNSW from all stored q8
    /// vectors (foreground and slow at scale), then persist it for fast
    /// cold starts. Skips small DBs (below the adaptive threshold ANN
    /// never serves). Prefers a persisted dump when the live corpus
    /// matches it exactly; rebuilds on any drift. See
    /// `rebuild_fragment_hnsw`.
    pub fn ensure_fragment_hnsw_built(&self) -> Result<bool, VectorDbError> {
        if self.fragment_hnsw.is_built()
            && self
                .fragment_hnsw_skips
                .load(std::sync::atomic::Ordering::Relaxed)
                == 0
        {
            return Ok(false);
        }
        if let Some(dir) = self.fragment_hnsw_dir.clone() {
            match self.load_fragment_hnsw_from(&dir) {
                Ok(true) => return Ok(true),
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!("fragment HNSW load refused ({error}); rebuilding");
                }
            }
        }
        if self.embedded_fragment_count()? as usize
            <= search_vector::hnsw::AdaptiveHnsw::for_fragments().threshold
        {
            return Ok(false);
        }
        self.rebuild_fragment_hnsw()?;
        if let Some(dir) = self.fragment_hnsw_dir.clone() {
            if let Err(error) = self.save_fragment_hnsw_to(&dir) {
                tracing::warn!("fragment HNSW persist skipped ({error})");
            }
        }
        Ok(true)
    }

    /// Whether a table exists (schema-gate input).
    pub fn has_table(&self, table: &str) -> bool {
        self.docs.has_table(table)
    }
}

#[cfg(test)]
#[path = "../../../tests/fragments.rs"]
mod fragment_tests;

#[cfg(test)]
#[path = "../../../tests/capabilities.rs"]
mod capability_tests;

#[cfg(test)]
#[path = "../../../tests/summaries.rs"]
mod summary_tests;

#[cfg(test)]
#[path = "../../../tests/graph_edges.rs"]
mod graph_edge_tests;

#[cfg(test)]
#[path = "../../../tests/file_status.rs"]
mod file_status_tests;
#[cfg(test)]
#[path = "../../../tests/query_phrases.rs"]
mod phrase_tests;

#[cfg(test)]
#[path = "../../../tests/node_sync.rs"]
mod node_sync_tests;

#[cfg(test)]
#[path = "../../../tests/schema.rs"]
mod schema_golden;

#[cfg(test)]
#[path = "../../../tests/fragment_hnsw_probe.rs"]
mod fragment_hnsw_probe;

#[cfg(test)]
#[path = "../../../tests/fragment_hnsw.rs"]
mod fragment_hnsw_tests;
