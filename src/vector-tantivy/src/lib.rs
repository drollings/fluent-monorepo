//! Tantivy lexical text-search backend behind the [`vector_seam::TextSearch`]
//! seam (the codanna `DocumentStore` shape: tantivy ranks the metadata pool,
//! vector search scores it — fusion is the caller's composition).
//!
//! One schema: `doc_id` (`u64`, stored, bit-cast from the seam's `i64`) plus
//! `text` (tokenized). RAM or file-backed (`MmapDirectory`); the file is the
//! index, reloaded manually after every commit batch.
//!
//! Failure posture (seam contract): construction can fail (`open` returns
//! `Result`); `index` is best-effort and `search` degrades to empty on any
//! backend failure — empty and unparseable queries recall nothing, never an
//! error, never a panic.

#![forbid(unsafe_code)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use tantivy::collector::TopDocs;
use tantivy::directory::MmapDirectory;
use tantivy::query::QueryParser;
use tantivy::schema::{Field, STORED, Schema, TEXT, Value};
use tantivy::{Index, IndexReader, IndexWriter, ReloadPolicy, TantivyDocument};

/// Tantivy-backed [`vector_seam::TextSearch`]. `Send + Sync` (writer behind
/// a mutex); no embedder, no runtime, no SQLite, no HNSW.
pub struct TantivyTextIndex {
    writer: Mutex<IndexWriter>,
    reader: IndexReader,
    parser: QueryParser,
    id_field: Field,
    text_field: Field,
    count: AtomicUsize,
}

/// Failures creating or opening the index (construction only — recall
/// itself never errors, per the seam contract).
#[derive(Debug, thiserror::Error)]
pub enum TantivyIndexError {
    /// The index directory could not be opened or created.
    #[error("tantivy text index directory: {0}")]
    Directory(#[from] tantivy::directory::error::OpenDirectoryError),
    /// The index could not be created, read, or searched.
    #[error("tantivy text index: {0}")]
    Tantivy(#[from] tantivy::TantivyError),
}

impl TantivyTextIndex {
    fn schema() -> (Schema, Field, Field) {
        let mut builder = Schema::builder();
        let id_field = builder.add_u64_field("doc_id", STORED);
        let text_field = builder.add_text_field("text", TEXT | STORED);
        (builder.build(), id_field, text_field)
    }

    fn assemble(
        index: &Index,
        id_field: Field,
        text_field: Field,
    ) -> Result<Self, TantivyIndexError> {
        let writer = index.writer(50_000_000)?;
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;
        let parser = QueryParser::for_index(index, vec![text_field]);
        Ok(Self {
            writer: Mutex::new(writer),
            reader,
            parser,
            id_field,
            text_field,
            count: AtomicUsize::new(0),
        })
    }

    /// Hermetic index (RAM directory, no filesystem).
    pub fn open_in_ram() -> Result<Self, TantivyIndexError> {
        let (schema, id_field, text_field) = Self::schema();
        let index = Index::create_in_ram(schema);
        Self::assemble(&index, id_field, text_field)
    }

    /// File-backed index (creates the directory layout on first use).
    pub fn open(path: &std::path::Path) -> Result<Self, TantivyIndexError> {
        std::fs::create_dir_all(path).map_err(|e| TantivyIndexError::Tantivy(e.into()))?;
        let (schema, id_field, text_field) = Self::schema();
        let dir = MmapDirectory::open(path)?;
        let index = Index::open_or_create(dir, schema)?;
        Self::assemble(&index, id_field, text_field)
    }

    fn commit_and_reload(&self, writer: &mut IndexWriter) {
        if writer.commit().is_ok() {
            let _ = self.reader.reload();
        }
    }
}

impl vector_seam::TextSearch for TantivyTextIndex {
    fn index(&self, id: i64, text: &str) {
        let Ok(mut writer) = self.writer.lock() else {
            return;
        };
        let mut doc = TantivyDocument::default();
        doc.add_u64(self.id_field, id as u64);
        doc.add_text(self.text_field, text);
        if writer.add_document(doc).is_err() {
            return;
        }
        self.commit_and_reload(&mut writer);
        self.count.fetch_add(1, Ordering::Relaxed);
    }

    fn search(&self, query: &str, k: usize) -> Vec<(i64, f32)> {
        if query.trim().is_empty() || k == 0 {
            return Vec::new();
        }
        let Ok(parsed) = self.parser.parse_query(query) else {
            return Vec::new();
        };
        let searcher = self.reader.searcher();
        let Ok(top) = searcher.search(&parsed, &TopDocs::with_limit(k).order_by_score()) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(top.len());
        for (score, addr) in top {
            let Ok(doc): Result<tantivy::TantivyDocument, _> = searcher.doc(addr) else {
                continue;
            };
            let Some(id) = doc
                .get_first(self.id_field)
                .and_then(|v| v.as_u64())
                .map(|u| u as i64)
            else {
                continue;
            };
            if score.is_finite() {
                out.push((id, score));
            }
        }
        out
    }

    fn len(&self) -> usize {
        self.count.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
#[path = "../tests/text_conformance.rs"]
mod text_conformance_tests;

#[cfg(test)]
#[path = "../tests/weight.rs"]
mod weight_tests;

#[cfg(test)]
#[path = "../tests/agreement.rs"]
mod agreement_tests;
