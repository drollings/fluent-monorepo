//! Text-searched tool recall: keyword union semantic, fused by RRF.
//!
//! Recall is deliberately two-armed: the keyword arm
//! (`knowledge::WordIndex` over name + description + tags) misses
//! paraphrases, and the semantic arm (cosine over description embeddings)
//! misses exact names with unhelpful embeddings. Neither arm is trusted
//! alone; `search-vector::math::rrf_merge` fuses them and
//! `top_k_by_score` truncates. An empty query, an empty index, or a
//! control-group query with no lexical or vector overlap yields no hits
//! (fail-closed, never match-all).
//!
//! Persistence: descriptors live in a `fluent-db` `SqliteStore` table
//! (new domain schema, shared typed helpers only); the word index and the
//! embedding map are rebuilt from it on open and updated incrementally on
//! `register`.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use fluent_db::error::DbError;
use fluent_db::store::SqliteStore;
use fluent_knowledge::{WordIndex, WordTokenizer};
use fluent_types::ToolDescriptor;

const RRF_K: f64 = 60.0;

/// One recall candidate: the tool name plus its fused RRF score. Higher is
/// more relevant; scores are only comparable within one `recall` call.
#[derive(Debug, Clone, PartialEq)]
pub struct RecallHit {
    pub name: String,
    pub score: f64,
}

/// One stored descriptor row: name, description, input-schema JSON,
/// tags JSON, optional embedding blob.
type StoredRow = (String, String, String, String, Option<Vec<u8>>);

pub struct ToolLibrary {
    store: SqliteStore,
    index: WordIndex,
    names: std::collections::HashSet<String>,
    embeddings: HashMap<String, Vec<f32>>,
}

impl ToolLibrary {
    pub fn open(path: &Path) -> Result<Self, DbError> {
        let store = SqliteStore::open(path)?;
        let mut lib = Self {
            store,
            index: WordIndex::new(),
            names: HashSet::new(),
            embeddings: HashMap::new(),
        };
        lib.init_schema()?;
        lib.load_all()?;
        Ok(lib)
    }

    pub fn open_in_memory() -> Result<Self, DbError> {
        let store = SqliteStore::open_in_memory()?;
        let lib = Self {
            store,
            index: WordIndex::new(),
            names: HashSet::new(),
            embeddings: HashMap::new(),
        };
        lib.init_schema()?;
        Ok(lib)
    }

    fn init_schema(&self) -> Result<(), DbError> {
        self.store.init_schema(
            "CREATE TABLE IF NOT EXISTS tools (
                name TEXT PRIMARY KEY,
                description TEXT NOT NULL,
                input_schema TEXT NOT NULL DEFAULT '{}',
                tags TEXT NOT NULL DEFAULT '[]',
                embedding BLOB
            );",
        )?;
        Ok(())
    }

    fn load_all(&mut self) -> Result<(), DbError> {
        let rows: Vec<StoredRow> = self.store.query_rows(
            "SELECT name, description, input_schema, tags, embedding FROM tools ORDER BY name",
            &[],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<Vec<u8>>>(4)?,
                ))
            },
        )?;
        for (name, description, input_schema, tags, embedding) in rows {
            let tags: Vec<String> = serde_json::from_str(&tags).unwrap_or_default();
            let input_schema: serde_json::Value =
                serde_json::from_str(&input_schema).unwrap_or(serde_json::Value::Null);
            self.names.insert(name.clone());
            self.index_text(
                &name,
                &ToolDescriptor {
                    name: name.clone(),
                    description,
                    input_schema,
                    tags,
                    version: 1,
                },
            );
            if let Some(blob) = embedding {
                if let Some(dim) = decode_embedding(&blob) {
                    self.embeddings.insert(name, dim);
                }
            }
        }
        Ok(())
    }

    fn search_text(desc: &ToolDescriptor) -> String {
        let mut text = format!("{} {}", desc.name, desc.description);
        for tag in &desc.tags {
            text.push(' ');
            text.push_str(tag);
        }
        text
    }

    fn index_text(&mut self, name: &str, desc: &ToolDescriptor) {
        self.index.remove_file(name);
        self.index.index_file(name, &Self::search_text(desc));
    }

    /// Register (or re-register) a tool: durable row first, then the
    /// in-memory keyword + semantic indexes. Re-registration replaces the
    /// row and re-indexes, so descriptions stay in sync with the store.
    pub fn register(
        &mut self,
        desc: &ToolDescriptor,
        embedding: Option<&[f32]>,
    ) -> Result<(), DbError> {
        let tags = serde_json::to_string(&desc.tags).unwrap_or_else(|_| "[]".to_string());
        let schema = serde_json::to_string(&desc.input_schema).unwrap_or_else(|_| "{}".to_string());
        let blob = embedding.map(encode_embedding);
        self.store.execute(
            "INSERT OR REPLACE INTO tools (name, description, input_schema, tags, embedding)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![desc.name, desc.description, schema, tags, blob],
        )?;
        self.index_text(&desc.name, desc);
        self.names.insert(desc.name.clone());
        if let Some(vector) = embedding {
            self.embeddings.insert(desc.name.clone(), vector.to_vec());
        } else {
            self.embeddings.remove(&desc.name);
        }
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// Fetch one registered descriptor by name. Used by the execution
    /// path to resolve recall hits back to full descriptors (recall
    /// order is preserved by the caller).
    pub fn descriptor(&self, name: &str) -> Option<ToolDescriptor> {
        let row: Option<(String, String, String)> = self
            .store
            .query_row(
                "SELECT description, input_schema, tags FROM tools WHERE name = ?1",
                &[&name as &dyn rusqlite::ToSql],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .ok()
            .flatten();
        let (description, input_schema, tags) = row?;
        Some(ToolDescriptor {
            name: name.to_string(),
            description,
            input_schema: serde_json::from_str(&input_schema).unwrap_or(serde_json::Value::Null),
            tags: serde_json::from_str(&tags).unwrap_or_default(),
            version: 1,
        })
    }

    /// Tokenize-then-union keyword recall, ranked by match count. Exposed
    /// for calibration: the F4 probe pins that this arm alone misses
    /// paraphrases.
    pub(crate) fn keyword_ranked(&self, query: &str) -> Vec<(String, usize)> {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for token in WordTokenizer::new(query) {
            let normalized = token.to_lowercase();
            if normalized.len() < 2 {
                continue;
            }
            for hit in self.index.search(&normalized) {
                *counts
                    .entry(self.index.hit_path(hit).to_string())
                    .or_default() += 1;
            }
        }
        let mut ranked: Vec<(String, usize)> = counts.into_iter().collect();
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ranked
    }

    /// Cosine-similarity recall over description embeddings, ranked
    /// descending. Exposed for calibration: the F4 probe pins that this
    /// arm alone misfires on exact names with unhelpful embeddings.
    pub(crate) fn semantic_ranked(&self, query_embedding: &[f32]) -> Vec<(String, f32)> {
        if query_embedding.is_empty() {
            return Vec::new();
        }
        let mut scored: Vec<(String, f32)> = self
            .embeddings
            .iter()
            .map(|(name, emb)| {
                (
                    name.clone(),
                    vector_math::cosine_similarity_f32(query_embedding, emb),
                )
            })
            .filter(|(_, similarity)| *similarity > 0.0)
            .collect();
        scored.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });
        scored
    }

    /// Fused recall: keyword rank ∪ semantic rank through RRF, truncated to
    /// `k`. Either arm may be empty; both empty yields empty. Rank positions
    /// are per-arm ordinals — the fused score is a task-value relevance
    /// proxy [T], never a correctness verdict.
    pub fn recall(&self, query: &str, query_embedding: Option<&[f32]>, k: usize) -> Vec<RecallHit> {
        if k == 0 {
            return Vec::new();
        }
        let keyword = self.keyword_ranked(query);
        let mut ids: HashMap<String, i64> = HashMap::new();
        let mut keyword_pairs = Vec::with_capacity(keyword.len());
        for (name, _count) in &keyword {
            let id = ids.len() as i64;
            let id = *ids.entry(name.clone()).or_insert(id);
            keyword_pairs.push((id, name.clone()));
        }
        let semantic = query_embedding
            .map(|query| self.semantic_ranked(query))
            .unwrap_or_default();
        let mut vector_pairs = Vec::with_capacity(semantic.len());
        for (name, _similarity) in &semantic {
            let id = ids.len() as i64;
            let id = *ids.entry(name.clone()).or_insert(id);
            vector_pairs.push((id, name.clone()));
        }
        if keyword_pairs.is_empty() && vector_pairs.is_empty() {
            return Vec::new();
        }
        let fused = search_vector::math::rrf_merge(keyword_pairs, vector_pairs, RRF_K);
        let hits: Vec<RecallHit> = fused
            .into_iter()
            .map(|(score, name)| RecallHit { name, score })
            .collect();
        common_core::score::top_k_by_score(hits, k, |hit| hit.score as f32, true)
    }
}

fn encode_embedding(embedding: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(embedding.len() * 4);
    for value in embedding {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes
}

fn decode_embedding(blob: &[u8]) -> Option<Vec<f32>> {
    if blob.len() % 4 != 0 {
        return None;
    }
    Some(
        blob.chunks_exact(4)
            .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
            .collect(),
    )
}

#[cfg(test)]
#[path = "../tests/recall.rs"]
mod tests;
