//! Concept-vector postings: one q8 row per fragment carrying
//! phrases, keyed by fragment rowid. Rung 3 searches these exact;
//! corpus ANN stays soak-gated. q8-only by agreement harness.

use rusqlite::params;

use super::VectorDbError;

/// One stored concept vector: owning file/fragment plus q8 bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConceptVectorRow {
    /// Owning file id (replace scope).
    pub file_id: String,
    /// Owning fragment id.
    pub fragment_id: String,
    /// q8 bytes (`quantized_to_bytes` form).
    pub q8: Vec<u8>,
}

impl ConceptVectorRow {
    pub(crate) fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            file_id: row.get(0)?,
            fragment_id: row.get(1)?,
            q8: row.get(2)?,
        })
    }
}

impl super::GuidanceSearchDb {
    /// Replace one file's concept vectors (delete + insert in one
    /// transaction). One row per fragment; later duplicates keep
    /// the first (same bytes anyway — pure function of phrases).
    pub fn replace_concept_vectors(
        &self,
        rows: &[ConceptVectorRow],
    ) -> Result<usize, VectorDbError> {
        if rows.is_empty() {
            return Ok(0);
        }
        let file_id = rows[0].file_id.clone();
        self.docs
            .sqlite_store()
            .transaction(|tx| {
                fluent_db::query::execute(
                    tx,
                    "DELETE FROM concept_vectors WHERE file_id = ?1",
                    rusqlite::params![file_id],
                )?;
                let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
                let mut inserted = 0_usize;
                for row in rows {
                    if !seen.insert(row.fragment_id.as_str()) {
                        continue;
                    }
                    inserted += fluent_db::query::execute(
                        tx,
                        "INSERT INTO concept_vectors
                         (fragment_rowid, file_id, q8)
                         SELECT f.rowid, ?2, ?3 FROM fragments f WHERE f.id = ?1",
                        rusqlite::params![row.fragment_id, row.file_id, row.q8],
                    )?;
                }
                Ok(inserted)
            })
            .map_err(VectorDbError::from)
    }

    /// All stored concept vectors, optionally file-filtered:
    /// fragment id plus decoded q8. Skips undecodable rows.
    pub fn concept_vectors_filtered(
        &self,
        file_ids: Option<&[String]>,
    ) -> Result<Vec<(String, search_vector::math::QuantizedEmbedding)>, VectorDbError> {
        use search_vector::math::quantized_from_bytes;
        let mut sql = "SELECT f.id, c.q8 FROM concept_vectors c \
             JOIN fragments f ON f.rowid = c.fragment_rowid"
            .to_string();
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(ids) = file_ids {
            if ids.is_empty() {
                return Ok(Vec::new());
            }
            let list = ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            sql.push_str(" WHERE f.file_id IN (");
            sql.push_str(&list);
            sql.push(')');
            for id in ids {
                values.push(rusqlite::types::Value::Text(id.clone()));
            }
        }
        let rows: Vec<(String, Vec<u8>)> = self
            .docs
            .sqlite_store()
            .with_conn(|conn| {
                fluent_db::query::query_rows_from_iter(conn, &sql, values, |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
            })
            .map_err(VectorDbError::from)?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, bytes)| quantized_from_bytes(&bytes).map(|q8| (id, q8)))
            .collect())
    }

    /// Concept-vector rows for one file (round-trip / purge checks).
    pub fn concept_vectors_for_file(
        &self,
        file_id: &str,
    ) -> Result<Vec<ConceptVectorRow>, VectorDbError> {
        self.docs
            .sqlite_store()
            .query_rows(
                "SELECT c.file_id, f.id, c.q8 FROM concept_vectors c \
                 JOIN fragments f ON f.rowid = c.fragment_rowid \
                 WHERE c.file_id = ?1 ORDER BY f.id",
                params![file_id],
                ConceptVectorRow::from_row,
            )
            .map_err(VectorDbError::from)
    }
}

#[cfg(test)]
#[path = "../../../tests/query_concepts.rs"]
mod concept_tests;
