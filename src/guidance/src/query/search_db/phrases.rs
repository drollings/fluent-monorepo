//! Phrase-posting operations over the guidance tables: identity
//! units (names, qualified names, signature heads, doc sentences,
//! headings) keyed by the ordered phrase key. Rows are written at
//! ingest beside word-lemma rows and read by the corroboration join;
//! word rows are untouched (dual-write, byte-identical read).

use std::collections::HashMap;

use fluent_db::error::DbError;
use rusqlite::params;

use super::VectorDbError;

/// One phrase posting: an identity unit naming a fragment's entity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhraseRecord {
    /// Owning file id (replace scope: one file's rows at a time).
    pub file_id: String,
    /// Owning fragment id.
    pub fragment_id: String,
    /// Ordered normalized phrase (`phrase_key` form).
    pub phrase: String,
    /// Unit kind: `name` | `qualified` | `signature` | `doc` | `heading`.
    pub kind: String,
}

impl PhraseRecord {
    pub(crate) fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            file_id: row.get(0)?,
            fragment_id: row.get(1)?,
            phrase: row.get(2)?,
            kind: row.get(3)?,
        })
    }
}

impl super::GuidanceSearchDb {
    /// Replace one file's phrase postings (delete + insert in one
    /// transaction). Phrase strings intern into the dictionary so
    /// repeated claims (license headers, common docs) store once.
    /// Postings whose fragment is unknown are skipped, never fatal:
    /// phrases ride the fragment commit, they never gate it.
    pub fn replace_phrases(&self, rows: &[PhraseRecord]) -> Result<usize, VectorDbError> {
        if rows.is_empty() {
            return Ok(0);
        }
        let file_id = rows[0].file_id.clone();
        self.docs
            .sqlite_store()
            .transaction(|tx| {
                fluent_db::query::execute(
                    tx,
                    "DELETE FROM fragment_phrases WHERE file_id = ?1",
                    rusqlite::params![file_id],
                )?;
                let mut term_of: HashMap<String, i64> = HashMap::new();
                let mut seen: std::collections::HashSet<(String, i64)> =
                    std::collections::HashSet::new();
                let mut inserted = 0_usize;
                for row in rows {
                    let phrase_id = Self::phrase_term_id(tx, &mut term_of, &row.phrase)?;
                    // One posting per (fragment, phrase): name and
                    // signature heads often normalize identically.
                    if !seen.insert((row.fragment_id.clone(), phrase_id)) {
                        continue;
                    }
                    inserted += fluent_db::query::execute(
                        tx,
                        "INSERT INTO fragment_phrases
                         (fragment_rowid, phrase_id, file_id, kind)
                         SELECT f.rowid, ?2, ?3, ?4 FROM fragments f WHERE f.id = ?1",
                        rusqlite::params![row.fragment_id, phrase_id, row.file_id, row.kind],
                    )?;
                }
                Ok(inserted)
            })
            .map_err(VectorDbError::from)
    }

    /// Phrase-posting rows for one file, ordered by fragment then phrase.
    pub fn phrases_for_file(&self, file_id: &str) -> Result<Vec<PhraseRecord>, VectorDbError> {
        self.docs
            .sqlite_store()
            .query_rows(
                "SELECT p.file_id, f.id, d.phrase, p.kind
                 FROM fragment_phrases p
                 JOIN fragments f ON f.rowid = p.fragment_rowid
                 JOIN phrase_terms d ON d.id = p.phrase_id
                 WHERE p.file_id = ?1 ORDER BY f.id, d.phrase",
                params![file_id],
                PhraseRecord::from_row,
            )
            .map_err(VectorDbError::from)
    }

    /// Identity phrases for one entity's fragments (unioned, ordered).
    /// The corroboration join reads these; missing rows mean no claim,
    /// an error (unharvested files corroborate nothing).
    pub fn phrases_for_entity(&self, entity_id: &str) -> Result<Vec<String>, VectorDbError> {
        self.docs
            .sqlite_store()
            .query_rows(
                "SELECT DISTINCT d.phrase
                 FROM fragment_phrases p
                 JOIN fragments f ON f.rowid = p.fragment_rowid
                 JOIN phrase_terms d ON d.id = p.phrase_id
                 WHERE f.id = ?1 OR f.grp = ?1 ORDER BY d.phrase",
                rusqlite::params![entity_id, entity_id],
                |row| row.get(0),
            )
            .map_err(VectorDbError::from)
    }

    /// Batched phrases for many entities in one round trip.
    /// Missing ids map to empty; one query per recall, not per candidate.
    pub fn phrases_for_entities(
        &self,
        entity_ids: &[String],
    ) -> Result<HashMap<String, Vec<String>>, VectorDbError> {
        let mut out: HashMap<String, Vec<String>> = HashMap::new();
        for id in entity_ids {
            out.insert(id.clone(), Vec::new());
        }
        if entity_ids.is_empty() {
            return Ok(out);
        }
        // One placeholder per id, twice (id match + group match).
        let one = entity_ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        let sql = format!(
            "SELECT f.id, f.grp, d.phrase
             FROM fragment_phrases p
             JOIN fragments f ON f.rowid = p.fragment_rowid
             JOIN phrase_terms d ON d.id = p.phrase_id
             WHERE f.id IN ({one}) OR f.grp IN ({one})
             ORDER BY f.id, d.phrase"
        );
        let values: Vec<rusqlite::types::Value> = entity_ids
            .iter()
            .chain(entity_ids.iter())
            .map(|id| rusqlite::types::Value::Text(id.clone()))
            .collect();
        let rows: Vec<(String, Option<String>, String)> = self
            .docs
            .sqlite_store()
            .with_conn(|conn| {
                fluent_db::query::query_rows_from_iter(
                    conn,
                    &sql,
                    values,
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
            })
            .map_err(VectorDbError::from)?;
        let wanted: std::collections::HashSet<&str> =
            entity_ids.iter().map(String::as_str).collect();
        for (frag_id, grp, phrase) in rows {
            // Attribute to each requested id this fragment belongs to.
            for key in [&frag_id, grp.as_deref().unwrap_or("")] {
                if wanted.contains(key) {
                    if let Some(list) = out.get_mut(key) {
                        if list.last().is_none_or(|last| last != &phrase) {
                            list.push(phrase.clone());
                        }
                    }
                }
            }
        }
        Ok(out)
    }

    /// Entities whose phrase postings cover every subword: each
    /// subword appears as a whole token in some phrase of the
    /// entity's fragments. Whole-token (`instr` on padded phrases)
    /// so `ast` never matches `past`. Ordered, bounded.
    pub fn entities_for_covering_phrases(
        &self,
        subwords: &[String],
        file_ids: Option<&[String]>,
        limit: usize,
    ) -> Result<Vec<String>, VectorDbError> {
        if subwords.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        // One EXISTS per subword: the entity covers it when any of
        // its fragments carries a phrase holding the whole token.
        let exists = |key: &str| {
            subwords
                .iter()
                .map(|_| {
                    format!(
                        "EXISTS (SELECT 1 FROM fragment_phrases p \
                          JOIN fragments f2 ON f2.rowid = p.fragment_rowid \
                          JOIN phrase_terms d ON d.id = p.phrase_id \
                          WHERE (f2.id = {key} OR f2.grp = {key}) \
                          AND instr(' ' || d.phrase || ' ', ' ' || ? || ' ') > 0)"
                    )
                })
                .collect::<Vec<_>>()
                .join(" AND ")
        };
        let file_filter = |alias: &str| {
            file_ids.map_or_else(String::new, |ids| {
                if ids.is_empty() {
                    " AND 1 = 0".to_string()
                } else {
                    let list = ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
                    format!(" AND {alias}.file_id IN ({list})")
                }
            })
        };
        let sql = format!(
            "SELECT DISTINCT f.id FROM fragments f WHERE {} {} \
             UNION SELECT DISTINCT f.grp FROM fragments f \
             WHERE f.grp IS NOT NULL AND f.grp <> '' AND {} {} \
             ORDER BY 1 LIMIT ?",
            exists("f.id"),
            file_filter("f"),
            exists("f.grp"),
            file_filter("f"),
        );
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        for _ in 0..2 {
            for sub in subwords {
                values.push(rusqlite::types::Value::Text(sub.clone()));
            }
            if let Some(ids) = file_ids {
                for id in ids {
                    values.push(rusqlite::types::Value::Text(id.clone()));
                }
            }
        }
        values.push(rusqlite::types::Value::Integer(limit as i64));
        self.docs
            .sqlite_store()
            .with_conn(|conn| {
                fluent_db::query::query_rows_from_iter(conn, &sql, values, |row| row.get(0))
            })
            .map_err(VectorDbError::from)
    }

    /// Dictionary entry point: the id for one phrase string, creating
    /// the term row on first use. Callers batch through a per-file cache.
    pub(super) fn phrase_term_id(
        tx: &rusqlite::Transaction<'_>,
        cache: &mut HashMap<String, i64>,
        phrase: &str,
    ) -> Result<i64, DbError> {
        if let Some(id) = cache.get(phrase) {
            return Ok(*id);
        }
        fluent_db::query::execute(
            tx,
            "INSERT OR IGNORE INTO phrase_terms(phrase) VALUES (?1)",
            rusqlite::params![phrase],
        )?;
        let id: i64 = tx.query_row(
            "SELECT id FROM phrase_terms WHERE phrase = ?1",
            rusqlite::params![phrase],
            |row| row.get(0),
        )?;
        cache.insert(phrase.to_string(), id);
        Ok(id)
    }
}
