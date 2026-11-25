//! `GuidanceSearchDb` as recall storage: converts between the P0 `search_types`
//! contracts and the fragment tables. P2 indexing writes through the
//! same seam (`upsert_fragments`); P1 ingestion and recall share it.
//!
//! M14.2: the `file_record` / `fragment_record` / `fragment_lemma`
//! translators stay here, not in `search-vector::db`. Both sides are
//! visible only in guidance: `search-vector` cannot import `guidance-core`
//! (it would close a dependency cycle — guidance already depends on
//! `search-vector` — and shared crates must never import guidance), and
//! moving the P0 domain types out to a shared crate is out of scope for
//! a thin-seam milestone. Single consumer, no promotion. Stays — pinned
//! by the `query_db_storage` round-trip tests.

use crate::query::search_db::{
    FileRecord, FragmentFilter, FragmentLemma, FragmentRecord, FragmentRow, GuidanceSearchDb,
    SymbolRecord,
};

use crate::query::plan::RecallError;
use crate::query::recall::{symbol_type_name, RecallStorage};
use crate::search_types::{
    CodeEntityModifier, CodeSymbolType, Entity, EntityFragment, EntityMetadata, FileInfo, FileKind,
    FragmentContent, FragmentSpan, ImageFormat, StorageFilter, StorageHit,
};

/// Recall storage over a `GuidanceSearchDb` fragment index.
pub struct GuidanceDbStorage<'a> {
    /// Open fragment index.
    pub db: &'a GuidanceSearchDb,
}

impl<'a> GuidanceDbStorage<'a> {
    /// Wrap an open database.
    #[must_use]
    pub fn new(db: &'a GuidanceSearchDb) -> Self {
        Self { db }
    }

    fn storage_hit(
        &self,
        id: &str,
        file_id: &str,
        score: f64,
        rank: usize,
    ) -> Result<Option<StorageHit>, RecallError> {
        let rows = self
            .db
            .fragments_for_entity(id)
            .map_err(|error| db_error(&error))?;
        let Some(major) = rows
            .iter()
            .find(|row| row.id == id)
            .or_else(|| rows.first())
        else {
            return Ok(None);
        };
        let Some(file) = self
            .db
            .get_file(file_id)
            .map_err(|error| db_error(&error))?
        else {
            return Ok(None);
        };
        Ok(Some(StorageHit {
            fragment: entity_fragment(major),
            file: file_info(&file),
            rank,
            score,
        }))
    }
}

fn db_error(error: &search_vector::VectorDbError) -> RecallError {
    RecallError::Db(error.to_string())
}

impl RecallStorage for GuidanceDbStorage<'_> {
    fn list_files(&self) -> Result<Vec<FileInfo>, RecallError> {
        Ok(self
            .db
            .list_files()
            .map_err(|error| db_error(&error))?
            .iter()
            .map(file_info)
            .collect())
    }

    fn search_fts(
        &self,
        query: &str,
        limit: usize,
        filter: &StorageFilter,
    ) -> Result<Vec<StorageHit>, RecallError> {
        let hits = self
            .db
            .search_fts(query, limit, &fragment_filter(filter))
            .map_err(|error| db_error(&error))?;
        hits.into_iter()
            .enumerate()
            .filter_map(|(index, hit)| {
                self.storage_hit(&hit.id, &hit.file_id, hit.score, index + 1)
                    .transpose()
            })
            .collect()
    }

    fn search_vector(
        &self,
        embedding: &[f32],
        limit: usize,
        filter: &StorageFilter,
    ) -> Result<Vec<StorageHit>, RecallError> {
        let hits = self
            .db
            .search_vector_fragments(embedding, limit, &fragment_filter(filter))
            .map_err(|error| db_error(&error))?;
        hits.into_iter()
            .enumerate()
            .filter_map(|(index, hit)| {
                self.storage_hit(&hit.id, &hit.file_id, hit.score, index + 1)
                    .transpose()
            })
            .collect()
    }

    fn search_lemmas(
        &self,
        lemmas: &[String],
        limit: usize,
        filter: &StorageFilter,
    ) -> Result<Vec<StorageHit>, RecallError> {
        let ids = self
            .db
            .fragments_for_lemmas(lemmas, limit)
            .map_err(|error| db_error(&error))?;
        let mut out = Vec::new();
        for (index, id) in ids.iter().enumerate() {
            let rows = self
                .db
                .fragments_for_entity(id)
                .map_err(|error| db_error(&error))?;
            let Some(major) = rows
                .iter()
                .find(|row| row.id == *id)
                .or_else(|| rows.first())
            else {
                continue;
            };
            if let Some(allowed) = &filter.file_ids {
                if !allowed.contains(&major.file_id) {
                    continue;
                }
            }
            let Some(file) = self
                .db
                .get_file(&major.file_id)
                .map_err(|error| db_error(&error))?
            else {
                continue;
            };
            out.push(StorageHit {
                fragment: entity_fragment(major),
                file: file_info(&file),
                rank: index + 1,
                score: 1.0,
            });
        }
        Ok(out)
    }

    fn search_summaries(
        &self,
        query: &str,
        limit: usize,
        filter: &StorageFilter,
    ) -> Result<Vec<StorageHit>, RecallError> {
        let hits = self
            .db
            .search_summaries(query, limit)
            .map_err(|error| db_error(&error))?;
        hits.into_iter()
            .enumerate()
            .filter(|(_, hit)| {
                filter
                    .file_ids
                    .as_ref()
                    .is_none_or(|allowed| allowed.contains(&hit.file_id))
            })
            .filter_map(|(index, hit)| {
                self.storage_hit(&hit.id, &hit.file_id, hit.score, index + 1)
                    .transpose()
            })
            .collect()
    }

    fn search_callers(
        &self,
        symbol: &str,
        limit: usize,
        filter: &StorageFilter,
    ) -> Result<Vec<StorageHit>, RecallError> {
        let hits = self
            .db
            .search_callers(symbol, limit, &fragment_filter(filter))
            .map_err(|error| db_error(&error))?;
        hits.into_iter()
            .enumerate()
            .filter_map(|(index, hit)| {
                self.storage_hit(&hit.id, &hit.file_id, hit.score, index + 1)
                    .transpose()
            })
            .collect()
    }

    fn get_entity(&self, entity_id: &str) -> Result<Option<(Entity, FileInfo)>, RecallError> {
        let rows = self
            .db
            .fragments_for_entity(entity_id)
            .map_err(|error| db_error(&error))?;
        let Some(major) = rows.iter().find(|row| row.id == entity_id) else {
            return Ok(None);
        };
        let Some(file) = self
            .db
            .get_file(&major.file_id)
            .map_err(|error| db_error(&error))?
        else {
            return Ok(None);
        };
        Ok(Some((entity_from_row(major), file_info(&file))))
    }

    fn list_entities_by_file(&self, file_id: &str) -> Result<Vec<(Entity, FileInfo)>, RecallError> {
        let ids = self
            .db
            .entity_ids_for_file(file_id)
            .map_err(|error| db_error(&error))?;
        let mut out = Vec::new();
        for id in ids {
            if let Some(pair) = self.get_entity(&id)? {
                out.push(pair);
            }
        }
        Ok(out)
    }
}

fn fragment_filter(filter: &StorageFilter) -> FragmentFilter {
    FragmentFilter {
        file_ids: filter.file_ids.clone(),
        group_ids: filter.group_ids.clone(),
        symbol_names: filter.symbol_names.clone(),
        symbol_types: filter.symbol_types.iter().map(symbol_type_name).collect(),
        modified_after: filter.modified_after,
        modified_before: filter.modified_before,
    }
}

/// Convert a P0 `FileInfo` into a file row for ingestion.
#[must_use]
pub fn file_record(file: &FileInfo) -> FileRecord {
    FileRecord {
        id: file.id.clone(),
        absolute_path: file.absolute_path.clone(),
        relative_path: file.relative_path.clone(),
        root_path: file.root_path.clone(),
        size_bytes: file.size_bytes,
        last_modified_time: file.last_modified_time,
        kind: file.kind.map(|kind| kind.as_str().to_string()),
        format: file.format.clone(),
        content_hash: file.content_hash.clone(),
        index_status: Some("indexed".to_string()),
        fail_count: 0,
        last_error: None,
    }
}

/// Convert a P0 `EntityFragment` into a fragment row (`cjk_text` and
/// `embedding` filled by the ingestion helper, not here).
#[must_use]
pub fn fragment_record(fragment: &EntityFragment) -> FragmentRecord {
    let (symbol_type, symbol_name, scope, signature, doc, modifiers, heading, heading_level) =
        match &fragment.metadata {
            Some(EntityMetadata::Code {
                symbol_type,
                symbol_name,
                scope,
                node_type: _,
                signature,
                doc,
                modifiers,
            }) => (
                Some(symbol_type_name(symbol_type)),
                symbol_name.clone(),
                scope.clone(),
                signature.clone(),
                doc.clone(),
                modifiers
                    .iter()
                    .map(|modifier| match modifier {
                        CodeEntityModifier::Exported => "exported",
                        CodeEntityModifier::Async => "async",
                        CodeEntityModifier::Static => "static",
                        CodeEntityModifier::Public => "public",
                        CodeEntityModifier::Private => "private",
                        CodeEntityModifier::Protected => "protected",
                        CodeEntityModifier::Internal => "internal",
                    })
                    .collect::<Vec<_>>()
                    .join(" "),
                None,
                None,
            ),
            Some(EntityMetadata::Markdown {
                heading,
                level,
                scope,
            }) => (
                None,
                None,
                scope.clone(),
                None,
                None,
                String::new(),
                heading.clone(),
                level.map(i64::from),
            ),
            None => (None, None, None, None, None, String::new(), None, None),
        };
    let (content_kind, content_text) = match &fragment.content {
        FragmentContent::Text { text } => {
            // Kind names the extractor family (code vs prose), not the
            // storage shape: every row here is text, but only code rows
            // join symbol recall. Unattributed rows stay `text`.
            let kind = match &fragment.metadata {
                Some(EntityMetadata::Code { .. }) => "code",
                Some(EntityMetadata::Markdown { .. }) => "markdown",
                None => "text",
            };
            (kind.to_string(), Some(text.clone()))
        }
        FragmentContent::Image { .. } => ("image".to_string(), None),
    };
    FragmentRecord {
        id: fragment.id.clone(),
        group: fragment.group.clone(),
        file_id: fragment.file_id.clone(),
        range_json: serde_json::to_string(&fragment.range).unwrap_or_else(|_| "{}".to_string()),
        content_kind,
        content_text,
        cjk_text: String::new(),
        symbol_type,
        symbol_name,
        scope,
        signature,
        doc,
        modifiers,
        heading,
        heading_level,
        embedding: None,
    }
}

/// Build a lemma row for the L2 table.
#[must_use]
pub fn fragment_lemma(fragment_id: &str, lemma: &str, confidence: f64) -> FragmentLemma {
    FragmentLemma {
        fragment_id: fragment_id.to_string(),
        lemma: lemma.to_string(),
        confidence,
    }
}

/// Content-stable symbol identity: file plus symbol path, never the
/// positional chunk index. Reorder and window-count edits keep it;
/// only renames, moves, and scope changes move it.
#[must_use]
pub fn stable_symbol_id(file_id: &str, name: Option<&str>, scope: Option<&str>) -> String {
    let mut id = String::with_capacity(file_id.len() + 3);
    id.push_str(file_id);
    id.push('#');
    if let Some(scope) = scope.filter(|scope| !scope.is_empty()) {
        id.push_str(scope);
        id.push_str("::");
    }
    id.push_str(name.unwrap_or("$symbol"));
    id
}

/// Interface fingerprint: name, type, scope, and normalized signature.
/// Body text never enters this hash, so a body-only edit keeps it stable.
#[must_use]
pub fn interface_hash_for_entity(fragment: &EntityFragment) -> String {
    let parts = match &fragment.metadata {
        Some(EntityMetadata::Code {
            symbol_type,
            symbol_name,
            scope,
            signature,
            ..
        }) => {
            let kind = match symbol_type {
                CodeSymbolType::Module => "module",
                CodeSymbolType::Class => "class",
                CodeSymbolType::Interface => "interface",
                CodeSymbolType::Function => "function",
                CodeSymbolType::Value => "value",
                CodeSymbolType::Alias => "alias",
            };
            let sig =
                crate::item_hashes::normalize_signature_text(signature.as_deref().unwrap_or(""));
            format!(
                "{kind}\0{}\0{}\0{sig}",
                symbol_name.as_deref().unwrap_or(""),
                scope.as_deref().unwrap_or("")
            )
        }
        Some(EntityMetadata::Markdown {
            heading,
            level,
            scope,
        }) => format!(
            "markdown\0{}\0{}\0{}",
            heading.as_deref().unwrap_or(""),
            level.map(|level| level.to_string()).unwrap_or_default(),
            scope.as_deref().unwrap_or("")
        ),
        None => String::new(),
    };
    common_core::hash::blake3_hex(parts.as_bytes())
}

/// Content fingerprint: the full fragment text as stored.
#[must_use]
pub fn content_hash_for_entity(fragment: &EntityFragment) -> String {
    let text = match &fragment.content {
        FragmentContent::Text { text } => text.as_str(),
        FragmentContent::Image { .. } => "",
    };
    common_core::hash::blake3_hex(text.as_bytes())
}

/// Identity row for one definition; `None` for chunks without metadata.
/// One row per (file, symbol, scope) under the content-stable id —
/// window chunks of one entity share the row, so chunk-count edits
/// never churn identity. Callers persist the returned rows alongside
/// fragments from the same harvest pass; reads stay on fragments
/// this milestone.
#[must_use]
pub fn symbol_record(fragment: &EntityFragment) -> Option<SymbolRecord> {
    let (name, scope) = match &fragment.metadata {
        Some(EntityMetadata::Code {
            symbol_name, scope, ..
        }) => (symbol_name.clone(), scope.clone()),
        Some(EntityMetadata::Markdown { heading, scope, .. }) => (heading.clone(), scope.clone()),
        None => return None,
    };
    // Module headers share the fragment's `$file` identity: the module
    // name is a display/search name, never a second symbol slot.
    let symbol_id = if matches!(
        fragment.metadata,
        Some(EntityMetadata::Code {
            symbol_type: CodeSymbolType::Module,
            ..
        })
    ) {
        crate::extractor::code::module_fragment_id(&fragment.file_id)
    } else {
        stable_symbol_id(&fragment.file_id, name.as_deref(), scope.as_deref())
    };
    Some(SymbolRecord {
        symbol_id,
        file_id: fragment.file_id.clone(),
        name,
        scope,
        interface_hash: interface_hash_for_entity(fragment),
    })
}

#[cfg(test)]
#[path = "../../tests/symbol_identity.rs"]
mod symbol_identity_tests;

pub(crate) fn file_info(file: &FileRecord) -> FileInfo {
    FileInfo {
        id: file.id.clone(),
        absolute_path: file.absolute_path.clone(),
        relative_path: file.relative_path.clone(),
        root_path: file.root_path.clone(),
        size_bytes: file.size_bytes,
        last_modified_time: file.last_modified_time,
        content_hash: None,
        kind: FileKind::parse_stored(file.kind.as_deref()),
        format: file.format.clone(),
        index_status: None,
    }
}

fn entity_fragment(row: &FragmentRow) -> EntityFragment {
    EntityFragment {
        id: row.id.clone(),
        group: row.group.clone(),
        file_id: row.file_id.clone(),
        range: serde_json::from_str(&row.range_json).unwrap_or(FragmentSpan::File),
        content: match &row.content_text {
            Some(text) => FragmentContent::Text { text: text.clone() },
            None => FragmentContent::Image {
                data: Vec::new(),
                format: ImageFormat::Png,
            },
        },
        metadata: row_metadata(row),
    }
}

fn entity_from_row(row: &FragmentRow) -> Entity {
    Entity {
        id: row
            .group
            .clone()
            .filter(|group| !group.is_empty())
            .unwrap_or_else(|| row.id.clone()),
        file_id: row.file_id.clone(),
        range: serde_json::from_str(&row.range_json).unwrap_or(FragmentSpan::File),
        content: match &row.content_text {
            Some(text) => FragmentContent::Text { text: text.clone() },
            None => FragmentContent::Image {
                data: Vec::new(),
                format: ImageFormat::Png,
            },
        },
        metadata: row_metadata(row),
    }
}

fn row_metadata(row: &FragmentRow) -> Option<EntityMetadata> {
    if let Some(symbol_type) = row.symbol_type.as_deref().and_then(parse_symbol_type) {
        return Some(EntityMetadata::Code {
            symbol_type,
            symbol_name: row.symbol_name.clone(),
            scope: row.scope.clone(),
            node_type: None,
            signature: row.signature.clone(),
            doc: row.doc.clone(),
            modifiers: row
                .modifiers
                .split_whitespace()
                .filter_map(parse_modifier)
                .collect(),
        });
    }
    if row.heading.is_some() {
        return Some(EntityMetadata::Markdown {
            heading: row.heading.clone(),
            level: row.heading_level.map(|level| level as u32),
            scope: row.scope.clone(),
        });
    }
    None
}

fn parse_symbol_type(name: &str) -> Option<CodeSymbolType> {
    match name {
        "module" => Some(CodeSymbolType::Module),
        "class" => Some(CodeSymbolType::Class),
        "interface" => Some(CodeSymbolType::Interface),
        "function" => Some(CodeSymbolType::Function),
        "value" => Some(CodeSymbolType::Value),
        "alias" => Some(CodeSymbolType::Alias),
        _ => None,
    }
}

fn parse_modifier(name: &str) -> Option<CodeEntityModifier> {
    match name {
        "exported" => Some(CodeEntityModifier::Exported),
        "async" => Some(CodeEntityModifier::Async),
        "static" => Some(CodeEntityModifier::Static),
        "public" => Some(CodeEntityModifier::Public),
        "private" => Some(CodeEntityModifier::Private),
        "protected" => Some(CodeEntityModifier::Protected),
        "internal" => Some(CodeEntityModifier::Internal),
        _ => None,
    }
}

#[cfg(test)]
#[path = "../../tests/query_db_storage.rs"]
mod tests;
