//! Compiled NLP tables persisted per state dir: content-keyed,
//! version-guarded, verify-by-hash. Served queries warm the shared
//! intent pipeline from the artifact (saving the per-rule regex
//! reprocessing); tests and unwarmed paths build fresh. The artifact
//! is a cache — rebuildable, refused on mismatch, never trusted.

use std::path::Path;

/// Compiled-tables file inside the sync state dir, beside the index.
pub const TABLES_FILE: &str = "nlp-tables.bin";

/// Envelope version for the file framing (not the tables: those
/// carry their own `format_version` and are refused on mismatch).
const ENVELOPE_VERSION: u32 = 1;

/// Store failure: serialization and IO only. Every fault degrades
/// to fresh-build — a missing or bad artifact never fails a query.
#[derive(Debug, thiserror::Error)]
pub enum TablesError {
    /// Artifact unwritable.
    #[error("tables unwritable: {0}")]
    Io(String),
}

/// Content key for this process's engine inputs: format version plus
/// the patterns and rule keys the tables derive from. Same inputs,
/// same key — a spacy upgrade or rule change misses the cache by
/// construction instead of serving stale tables.
#[must_use]
pub fn content_key() -> String {
    let mut joined = spacy_rs::tokenizer::COMPILED_TABLES_VERSION
        .to_le_bytes()
        .to_vec();
    joined.extend_from_slice(spacy_rs::lang::en::patterns::PREFIX_PATTERN.as_bytes());
    joined.extend_from_slice(spacy_rs::lang::en::patterns::SUFFIX_PATTERN.as_bytes());
    joined.extend_from_slice(spacy_rs::lang::en::patterns::INFIX_PATTERN.as_bytes());
    joined.extend_from_slice(spacy_rs::lang::url::URL_PATTERN.as_bytes());
    for (key, _) in spacy_rs::lang::en::exceptions::RULES {
        joined.extend_from_slice(key.as_bytes());
        joined.push(0);
    }
    common_core::hash::blake3_hex(&joined)
}

/// Framed artifact: envelope version, content key, canonical JSON.
#[derive(serde::Serialize, serde::Deserialize)]
struct Envelope {
    version: u32,
    key: String,
    tables: spacy_rs::tokenizer::CompiledTables,
}

/// Persist one snapshot beside the index (atomic; overwrites).
pub fn save_tables(
    state_dir: &Path,
    tables: &spacy_rs::tokenizer::CompiledTables,
) -> Result<(), TablesError> {
    let raw = serde_json::to_string(&Envelope {
        version: ENVELOPE_VERSION,
        key: content_key(),
        tables: tables.clone(),
    })
    .map_err(|error| TablesError::Io(format!("tables unserializable: {error}")))?;
    common_core::io::write_atomic(&state_dir.join(TABLES_FILE), raw.as_bytes())
        .map_err(|error| TablesError::Io(format!("{error}")))?;
    Ok(())
}

/// Load a snapshot: `None` on any fault (missing, corrupt, wrong
/// envelope, key drift, foreign table version) — the caller builds
/// fresh instead of guessing.
#[must_use]
pub fn load_tables(state_dir: &Path) -> Option<spacy_rs::tokenizer::CompiledTables> {
    let raw = std::fs::read(state_dir.join(TABLES_FILE)).ok()?;
    let envelope: Envelope = serde_json::from_slice(&raw).ok()?;
    if envelope.version != ENVELOPE_VERSION || envelope.key != content_key() {
        return None;
    }
    if envelope.tables.format_version != spacy_rs::tokenizer::COMPILED_TABLES_VERSION {
        return None;
    }
    Some(envelope.tables)
}
