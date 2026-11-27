//! SQLite FTS5 fragment index: one weighted lexical index over symbol
//! rows (AND-first, OR fallback, filter pushdown). External-content
//! FTS over a plain content table, so sqlite CLI forensics stay
//! available and triggers are created once at build — steady-state
//! opens run zero DDL. No ANN artifacts until a bake-off buys them.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt::Write as _;
use std::path::Path;

/// Index file inside the sync state dir.
pub const INDEX_FILE: &str = "index.db";
/// FTS column weights in DDL order
/// (`content_text, symbol_name, doc, cjk_text`): symbol-first, so
/// definitions outrank mentions.
pub const FTS_COLUMN_WEIGHTS: [f64; 4] = [1.0, 2.0, 1.0, 1.0];

/// Call-site row: what the index records per unresolved call.
#[derive(Debug, Clone)]
pub struct CallRow {
    /// Calling file (workspace-relative).
    pub file: String,
    /// Enclosing symbol, if any.
    pub caller: Option<String>,
    /// 1-based call line.
    pub line: u32,
    /// Callee text as written.
    pub raw: String,
    /// Normalized callee name.
    pub callee: String,
}

/// Index failure: build/write faults plus read faults, never silent.
#[derive(Debug, thiserror::Error)]
pub enum IndexError {
    /// SQLite fault (DDL, write, or read).
    #[error("sqlite fault: {0}")]
    Db(String),
    /// File read fault while slicing symbol spans.
    #[error("file unreadable: {0}")]
    Io(String),
}

impl From<rusqlite::Error> for IndexError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Db(error.to_string())
    }
}

/// One ranked recall hit: identity plus score, never line numbers.
#[derive(Debug, Clone)]
pub struct IndexHit {
    /// Fragment id (`path + name + start`, content-stable).
    pub id: String,
    /// Workspace-relative file path.
    pub path: String,
    /// Symbol name.
    pub name: String,
    /// Symbol kind (`function`, `class`, `method`).
    pub kind: String,
    /// 1-based span start.
    pub start_line: u32,
    /// 1-based span end.
    pub end_line: u32,
    /// `-bm25` (higher is better).
    pub score: f64,
}

/// Recall filter pushed into the query: path allow-list only.
/// `None` selects every file; `Some([])` selects none (fail-closed).
#[derive(Debug, Clone, Default)]
pub struct SearchFilter {
    /// Workspace-relative paths to include.
    pub paths: Option<Vec<String>>,
}

impl SearchFilter {
    /// No path selection: every indexed file.
    #[must_use]
    pub fn all() -> Self {
        Self { paths: None }
    }
}

/// Schema: content table (forensics-friendly) plus external-content
/// FTS plus sync triggers, applied once per fresh database. Read
/// opens never run DDL, so concurrent readers cannot trip the
/// trigger-refresh race.
fn apply_schema(conn: &rusqlite::Connection) -> Result<(), IndexError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS files(
           path TEXT PRIMARY KEY,
           hash TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS fragments(
           id TEXT PRIMARY KEY,
           file_path TEXT NOT NULL REFERENCES files(path),
           symbol_name TEXT NOT NULL,
           symbol_kind TEXT NOT NULL,
           start_line INTEGER NOT NULL,
           end_line INTEGER NOT NULL,
           content_text TEXT NOT NULL,
           doc TEXT NOT NULL DEFAULT '',
           cjk_text TEXT NOT NULL DEFAULT ''
         );
         CREATE INDEX IF NOT EXISTS idx_frag_file ON fragments(file_path);
         CREATE INDEX IF NOT EXISTS idx_frag_symbol ON fragments(symbol_name);
         CREATE TABLE IF NOT EXISTS calls(
           file_path TEXT NOT NULL,
           caller_symbol TEXT,
           line INTEGER NOT NULL,
           raw TEXT NOT NULL,
           callee TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_calls_callee ON calls(callee);
         CREATE INDEX IF NOT EXISTS idx_calls_caller ON calls(caller_symbol);
         CREATE TABLE IF NOT EXISTS file_imports(
           file_path TEXT NOT NULL,
           specifier TEXT NOT NULL,
           PRIMARY KEY (file_path, specifier)
         );
         CREATE INDEX IF NOT EXISTS idx_imports_file ON file_imports(file_path);
         CREATE VIRTUAL TABLE IF NOT EXISTS fragments_fts USING fts5(
           content_text, symbol_name, doc, cjk_text,
           tokenize='unicode61 remove_diacritics 2',
           content='fragments', content_rowid='rowid');
         CREATE TRIGGER IF NOT EXISTS fragments_ai AFTER INSERT ON fragments BEGIN
           INSERT INTO fragments_fts(rowid, content_text, symbol_name, doc, cjk_text)
           VALUES (new.rowid, new.content_text, new.symbol_name, new.doc, new.cjk_text);
         END;
         CREATE TRIGGER IF NOT EXISTS fragments_ad AFTER DELETE ON fragments BEGIN
           INSERT INTO fragments_fts(fragments_fts, rowid, content_text, symbol_name, doc, cjk_text)
           VALUES ('delete', old.rowid, old.content_text, old.symbol_name, old.doc, old.cjk_text);
         END;
         CREATE TRIGGER IF NOT EXISTS fragments_au AFTER UPDATE ON fragments BEGIN
           INSERT INTO fragments_fts(fragments_fts, rowid, content_text, symbol_name, doc, cjk_text)
           VALUES ('delete', old.rowid, old.content_text, old.symbol_name, old.doc, old.cjk_text);
           INSERT INTO fragments_fts(rowid, content_text, symbol_name, doc, cjk_text)
           VALUES (new.rowid, new.content_text, new.symbol_name, new.doc, new.cjk_text);
         END;",
    )?;
    Ok(())
}

/// FTS `MATCH` over the text/symbol columns; `None` when nothing is
/// indexable — callers return empty, never match-all. Query-side
/// tokenizing composes the shared string helpers; only the column
/// bindings are index-specific.
#[must_use]
pub fn build_fts_match(query: &str) -> Option<String> {
    use common_core::string::{cjk_bigrams, fts_match_tokens, fts_quote};
    let ascii = fts_match_tokens(query);
    let bigrams = cjk_bigrams(query);
    let mut parts = Vec::new();
    if !ascii.is_empty() {
        let or: Vec<String> = ascii.iter().map(|token| fts_quote(token)).collect();
        parts.push(format!(
            "{{content_text symbol_name doc}} : ({})",
            or.join(" OR ")
        ));
    }
    if !bigrams.is_empty() {
        let or: Vec<String> = bigrams.iter().map(|bigram| fts_quote(bigram)).collect();
        parts.push(format!("cjk_text : ({})", or.join(" OR ")));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" OR "))
    }
}

/// AND-first precision variant: conjunction per axis, OR across axes.
/// Empty exactly when the OR form is empty.
#[must_use]
pub fn build_fts_match_and(query: &str) -> Option<String> {
    use common_core::string::{cjk_bigrams, fts_match_tokens, fts_quote};
    let ascii = fts_match_tokens(query);
    let bigrams = cjk_bigrams(query);
    let mut parts = Vec::new();
    if !ascii.is_empty() {
        let and: Vec<String> = ascii.iter().map(|token| fts_quote(token)).collect();
        parts.push(format!(
            "{{content_text symbol_name doc}} : ({})",
            and.join(" AND ")
        ));
    }
    if !bigrams.is_empty() {
        let and: Vec<String> = bigrams.iter().map(|bigram| fts_quote(bigram)).collect();
        parts.push(format!("cjk_text : ({})", and.join(" AND ")));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" OR "))
    }
}

/// Fragment id: content-stable, root-independent (paths are relative).
fn fragment_id(path: &str, name: &str, start_line: u32) -> String {
    format!("{path}\0{name}\0{start_line}")
}

/// Symbol span sliced from live file text; out-of-range spans clamp
/// instead of failing the file.
#[must_use]
pub(crate) fn span_text(text: &str, start_line: u32, end_line: u32) -> String {
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return String::new();
    }
    let start = (start_line.max(1) - 1) as usize;
    let end = (end_line.max(start as u32 + 1) - 1) as usize;
    let end = end.min(lines.len().saturating_sub(1));
    let start = start.min(end);
    lines[start..=end].join("\n")
}

/// Normalize one file batch's calls with the exact rules the
/// table insert uses (resolved callee, enclosing caller, empties
/// dropped): the same rows the calls table gets, computed once so
/// the relationship map, the table, and sync's invalidation cannot
/// drift apart. `caller` is `None` for module-level calls, which
/// still index as rows but name no fragment.
#[must_use]
pub fn normalized_calls(upserts: &[(String, crate::extract::FileSymbols)]) -> Vec<CallRow> {
    let mut batch = Vec::new();
    for (rel, table) in upserts {
        for call in &table.calls {
            let callee = crate::resolve::callee_name(&call.name);
            if callee.is_empty() {
                continue;
            }
            batch.push(CallRow {
                file: rel.clone(),
                caller: crate::resolve::enclosing(&table.symbols, call.line),
                line: call.line,
                raw: call.name.clone(),
                callee: callee.to_string(),
            });
        }
    }
    batch
}

/// Files outside `stale` (and not `deleted`) whose fragments
/// embed names from edges this batch adds or removes: the defining
/// files of every endpoint symbol on a changed edge, found via the
/// stored graph. Old edges scope to files this sync touches (stale
/// plus deleted — a removed file's old edges still name live
/// fragments); new edges are the batch's own normalized calls.
/// Caller-less edges are skipped: they enter neither relationship
/// map, so they move no fragment. Sync re-parses exactly these, one
/// round — re-parsed files are byte-identical, so their own edges
/// cannot change further.
pub fn edge_affected_files(
    conn: &rusqlite::Connection,
    new_calls: &[CallRow],
    stale: &BTreeSet<String>,
    deleted: &BTreeSet<String>,
) -> Result<Vec<String>, IndexError> {
    type Edge = (String, String);
    let mut old: BTreeSet<Edge> = BTreeSet::new();
    {
        let mut rows = conn
            .prepare("SELECT file_path, caller_symbol, callee FROM calls")
            .map_err(|error| IndexError::Db(error.to_string()))?;
        let mapped = rows
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|error| IndexError::Db(error.to_string()))?;
        for row in mapped {
            let (file, caller, callee): (String, Option<String>, String) =
                row.map_err(|error| IndexError::Db(error.to_string()))?;
            if let Some(caller) = caller {
                if stale.contains(&file) || deleted.contains(&file) {
                    old.insert((caller, callee));
                }
            }
        }
    }
    let new: BTreeSet<Edge> = new_calls
        .iter()
        .filter_map(|call| {
            call.caller
                .clone()
                .map(|caller| (caller, call.callee.clone()))
        })
        .collect();
    let mut changed: BTreeSet<String> = BTreeSet::new();
    for (caller, callee) in old.symmetric_difference(&new) {
        changed.insert(caller.clone());
        changed.insert(callee.clone());
    }
    if changed.is_empty() {
        return Ok(Vec::new());
    }
    let mut affected = BTreeSet::new();
    {
        let mut files = conn
            .prepare("SELECT DISTINCT file_path, symbol_name FROM fragments")
            .map_err(|error| IndexError::Db(error.to_string()))?;
        let mapped = files
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|error| IndexError::Db(error.to_string()))?;
        for row in mapped {
            let (file, symbol): (String, String) =
                row.map_err(|error| IndexError::Db(error.to_string()))?;
            if changed.contains(&symbol) && !stale.contains(&file) && !deleted.contains(&file) {
                affected.insert(file);
            }
        }
    }
    Ok(affected.into_iter().collect())
}

/// Relationship names reachable per fragment: callees of this
/// symbol plus every known caller of this symbol name, cross-file
/// included. Bare resolved tokens the FTS already tokenizes;
/// anything already present as a surface token stays out, so the
/// column only gains what raw source cannot say.
fn related_names(
    rel: &str,
    symbol: &str,
    content_tokens: &HashSet<String>,
    callees_of: &BTreeMap<(String, String), BTreeSet<String>>,
    callers_of: &BTreeMap<String, BTreeSet<String>>,
) -> Vec<String> {
    let mut names = BTreeSet::new();
    if let Some(callees) = callees_of.get(&(rel.to_string(), symbol.to_string())) {
        names.extend(callees.iter().cloned());
    }
    if let Some(callers) = callers_of.get(symbol) {
        names.extend(callers.iter().cloned());
    }
    names
        .into_iter()
        .filter(|name| {
            !content_tokens.contains(&name.to_lowercase()) && !name.eq_ignore_ascii_case(symbol)
        })
        .collect()
}

/// What one index build changed: fragment rows dropped and
/// landed. Files/calls/imports refresh per upserted file regardless
/// (cheap plain tables, no FTS triggers); fragments are the
/// accounted unit because triggers make them the expensive one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexBuildReport {
    /// Fragment rows deleted.
    pub fragments_deleted: usize,
    /// Fragment rows inserted.
    pub fragments_inserted: usize,
}

/// Build (or incrementally refresh) the index: upsert files in one
/// transaction, delete purged paths, FTS follows via triggers. Fresh
/// databases take the full corpus; later syncs pass only stale files
/// plus deletions.
pub fn build_index(
    db_path: &Path,
    root: &Path,
    upserts: &[(String, crate::extract::FileSymbols)],
    deletes: &[String],
) -> Result<(), IndexError> {
    build_index_with(db_path, root, upserts, deletes, &BTreeSet::new()).map(|_| ())
}

/// Build with a skip set: `(file, symbol)` rows whose stored content
/// is already current (verified by the caller against receipts) keep
/// their rows untouched — no delete, no insert, no FTS churn. The
/// caller guarantees skipped rows need no related-name refresh
/// (their files carry no changed edges); missing rows always land
/// regardless of the set. Returns per-fragment churn for the
/// receipt-driven reindex bars.
pub fn build_index_with(
    db_path: &Path,
    root: &Path,
    upserts: &[(String, crate::extract::FileSymbols)],
    deletes: &[String],
    skip: &BTreeSet<(String, String)>,
) -> Result<IndexBuildReport, IndexError> {
    let conn =
        fluent_db::sqlite::open_wal(db_path).map_err(|error| IndexError::Db(error.to_string()))?;
    apply_schema(&conn)?;
    let tx = conn
        .unchecked_transaction()
        .map_err(|error| IndexError::Db(error.to_string()))?;
    let mut report = IndexBuildReport::default();
    {
        let mut delete_fragments = tx
            .prepare_cached("DELETE FROM fragments WHERE file_path = ?1")
            .map_err(|error| IndexError::Db(error.to_string()))?;
        let mut delete_file = tx
            .prepare_cached("DELETE FROM files WHERE path = ?1")
            .map_err(|error| IndexError::Db(error.to_string()))?;
        let mut insert_file = tx
            .prepare_cached(
                "INSERT INTO files(path, hash) VALUES (?1, ?2)
                 ON CONFLICT(path) DO UPDATE SET hash = excluded.hash",
            )
            .map_err(|error| IndexError::Db(error.to_string()))?;
        let mut insert_fragment = tx
            .prepare_cached(
                "INSERT OR REPLACE INTO fragments
                 (id, file_path, symbol_name, symbol_kind, start_line, end_line,
                  content_text, doc, cjk_text)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )
            .map_err(|error| IndexError::Db(error.to_string()))?;
        let mut delete_calls = tx
            .prepare_cached("DELETE FROM calls WHERE file_path = ?1")
            .map_err(|error| IndexError::Db(error.to_string()))?;
        let mut delete_imports = tx
            .prepare_cached("DELETE FROM file_imports WHERE file_path = ?1")
            .map_err(|error| IndexError::Db(error.to_string()))?;
        let mut insert_call = tx
            .prepare_cached(
                "INSERT INTO calls
                 (file_path, caller_symbol, line, raw, callee)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )
            .map_err(|error| IndexError::Db(error.to_string()))?;
        let mut insert_import = tx
            .prepare_cached(
                "INSERT OR IGNORE INTO file_imports (file_path, specifier) VALUES (?1, ?2)",
            )
            .map_err(|error| IndexError::Db(error.to_string()))?;
        let mut delete_fragment_name = tx
            .prepare_cached("DELETE FROM fragments WHERE file_path = ?1 AND symbol_name = ?2")
            .map_err(|error| IndexError::Db(error.to_string()))?;
        let mut existing_names = tx
            .prepare_cached("SELECT symbol_name FROM fragments WHERE file_path = ?1")
            .map_err(|error| IndexError::Db(error.to_string()))?;
        for path in deletes {
            let dropped = delete_fragments
                .execute(rusqlite::params![path])
                .map_err(|error| IndexError::Db(error.to_string()))?;
            report.fragments_deleted += dropped;
            delete_file
                .execute(rusqlite::params![path])
                .map_err(|error| IndexError::Db(error.to_string()))?;
            delete_calls
                .execute(rusqlite::params![path])
                .map_err(|error| IndexError::Db(error.to_string()))?;
            delete_imports
                .execute(rusqlite::params![path])
                .map_err(|error| IndexError::Db(error.to_string()))?;
        }
        // Upserted files drop their calls and imports up front (cheap
        // plain tables, no FTS triggers); fragment rows follow the
        // skip set per file below, and the files row upserts in place
        // (delete+insert would violate the fragments foreign key
        // while skipped rows still reference it).
        for (rel, _) in upserts {
            delete_calls
                .execute(rusqlite::params![rel])
                .map_err(|error| IndexError::Db(error.to_string()))?;
            delete_imports
                .execute(rusqlite::params![rel])
                .map_err(|error| IndexError::Db(error.to_string()))?;
        }
        // Relationship completion: stored calls (files outside
        // this batch, post-delete state) plus the batch's calls.
        // Order-free given the caller's contract: the batch must
        // already contain every file whose embedded names its edges
        // change (sync computes this set); composition then cannot
        // move the final graph.
        let batch = normalized_calls(upserts);
        let mut by_file: BTreeMap<&str, Vec<&CallRow>> = BTreeMap::new();
        for call in &batch {
            by_file.entry(call.file.as_str()).or_default().push(call);
        }
        let mut callees_of: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
        let mut callers_of: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        {
            let mut prior = tx
                .prepare("SELECT file_path, caller_symbol, callee FROM calls")
                .map_err(|error| IndexError::Db(error.to_string()))?;
            let rows = prior
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })
                .map_err(|error| IndexError::Db(error.to_string()))?;
            for row in rows {
                let (file, caller, callee): (String, Option<String>, String) =
                    row.map_err(|error| IndexError::Db(error.to_string()))?;
                if let Some(caller) = caller {
                    callees_of
                        .entry((file, caller.clone()))
                        .or_default()
                        .insert(callee.clone());
                    callers_of.entry(callee).or_default().insert(caller);
                }
            }
        }
        for call in &batch {
            if let Some(caller) = &call.caller {
                callees_of
                    .entry((call.file.clone(), caller.clone()))
                    .or_default()
                    .insert(call.callee.clone());
                callers_of
                    .entry(call.callee.clone())
                    .or_default()
                    .insert(caller.clone());
            }
        }
        let preloaded_names: BTreeMap<String, Vec<String>> = if skip.is_empty() {
            BTreeMap::new()
        } else {
            let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
            let mut scan = tx
                .prepare("SELECT file_path, symbol_name FROM fragments")
                .map_err(|error| IndexError::Db(error.to_string()))?;
            let rows = scan
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(|error| IndexError::Db(error.to_string()))?;
            for row in rows {
                let (file, name): (String, String) =
                    row.map_err(|error| IndexError::Db(error.to_string()))?;
                map.entry(file).or_default().push(name);
            }
            map
        };
        for (rel, table) in upserts {
            let text = std::fs::read_to_string(root.join(rel))
                .map_err(|error| IndexError::Io(format!("{rel}: {error}")))?;
            let hash = common_core::hash::blake3_hex(text.as_bytes());
            insert_file
                .execute(rusqlite::params![rel, hash])
                .map_err(|error| IndexError::Db(error.to_string()))?;
            // Receipt-driven skip: symbols the caller verified unchanged
            // keep their rows (no delete, no insert, no FTS churn).
            // Overloads share a name, so a skipped name with anything
            // but exactly one stored and one fresh row rewrites fully
            // instead of guessing which overload is current.
            // Single preload when the skip set is non-empty: one
            // full-table scan replaces N per-file queries; the per-file
            // query below stays as the fallback for the empty-skip path
            // (a second source of truth is forbidden).
            let mut skipped: BTreeSet<&str> = BTreeSet::new();
            if table
                .symbols
                .iter()
                .any(|symbol| skip.contains(&(rel.clone(), symbol.name.clone())))
            {
                let stored: Vec<String> = if let Some(pre) = preloaded_names.get(rel) {
                    pre.clone()
                } else {
                    existing_names
                        .query_map([rel], |row| row.get(0))
                        .map_err(|error| IndexError::Db(error.to_string()))?
                        .collect::<Result<_, _>>()
                        .map_err(|error| IndexError::Db(error.to_string()))?
                };
                for symbol in &table.symbols {
                    let name = symbol.name.as_str();
                    if skip.contains(&(rel.clone(), symbol.name.clone()))
                        && stored.iter().filter(|n| n.as_str() == name).count() == 1
                        && table.symbols.iter().filter(|s| s.name == name).count() == 1
                    {
                        skipped.insert(name);
                    }
                }
                if skipped.len() == table.symbols.len() && !table.symbols.is_empty() {
                    // Every symbol verified unchanged: fragments stay,
                    // calls and imports still refresh below.
                } else if skipped.is_empty() {
                    let dropped = delete_fragments
                        .execute(rusqlite::params![rel])
                        .map_err(|error| IndexError::Db(error.to_string()))?;
                    report.fragments_deleted += dropped;
                } else {
                    let new_names: BTreeSet<&str> =
                        table.symbols.iter().map(|s| s.name.as_str()).collect();
                    for stored_name in &stored {
                        if !new_names.contains(stored_name.as_str())
                            || !skipped.contains(stored_name.as_str())
                        {
                            report.fragments_deleted += delete_fragment_name
                                .execute(rusqlite::params![rel, stored_name])
                                .map_err(|error| IndexError::Db(error.to_string()))?;
                        }
                    }
                }
            } else {
                let dropped = delete_fragments
                    .execute(rusqlite::params![rel])
                    .map_err(|error| IndexError::Db(error.to_string()))?;
                report.fragments_deleted += dropped;
            }
            let docs = crate::detectors::extract_doc_comments(rel, &text, &table.symbols);
            let by_symbol = crate::detectors::docs_by_symbol(&docs);
            let write_all = skipped.is_empty();
            for symbol in &table.symbols {
                if !write_all && skipped.contains(symbol.name.as_str()) {
                    continue;
                }
                let kind = match symbol.kind {
                    crate::extract::SymbolKind::Function => "function",
                    crate::extract::SymbolKind::Class => "class",
                    crate::extract::SymbolKind::Method => "method",
                    crate::extract::SymbolKind::Module => "module",
                    crate::extract::SymbolKind::Constant => "constant",
                    crate::extract::SymbolKind::Section => "section",
                };
                let content = span_text(&text, symbol.start_line, symbol.end_line);
                // Doc prose into its own column: the query side
                // already addresses it (every MATCH group names
                // content, symbol, and doc), so an empty doc is an
                // unservable class, not a neutral default. Lemmas
                // appended the same way as content, for symmetry.
                let doc = match by_symbol.get(&(symbol.name.as_str(), symbol.start_line)) {
                    Some(prose) => {
                        let novel = super::lemma::novel_lemmas(prose);
                        if novel.is_empty() {
                            (*prose).to_string()
                        } else {
                            format!("{prose} {}", novel.join(" "))
                        }
                    }
                    None => String::new(),
                };
                // Denormalized relationship names: bare resolved
                // tokens the raw span cannot say (cross-file callers,
                // normalized callee forms). Anything already present
                // as a surface token stays out — the column only
                // gains what the source cannot.
                let present: std::collections::HashSet<String> =
                    format!("{} {content}", symbol.name)
                        .split(|c: char| !c.is_alphanumeric() && c != '_')
                        .filter(|token| !token.is_empty())
                        .map(str::to_lowercase)
                        .collect();
                let related = related_names(rel, &symbol.name, &present, &callees_of, &callers_of);
                let content = if related.is_empty() {
                    content
                } else {
                    format!("{content} {}", related.join(" "))
                };
                let novel = super::lemma::novel_lemmas(&content);
                let content = if novel.is_empty() {
                    content
                } else {
                    format!("{content} {}", novel.join(" "))
                };
                let cjk = common_core::string::cjk_bigrams(&format!("{} {content}", symbol.name))
                    .join(" ");
                insert_fragment
                    .execute(rusqlite::params![
                        fragment_id(rel, &symbol.name, symbol.start_line),
                        rel,
                        symbol.name,
                        kind,
                        symbol.start_line,
                        symbol.end_line,
                        content,
                        doc,
                        cjk,
                    ])
                    .map_err(|error| IndexError::Db(error.to_string()))?;
                report.fragments_inserted += 1;
            }
            for import in &table.imports {
                insert_import
                    .execute(rusqlite::params![rel, import])
                    .map_err(|error| IndexError::Db(error.to_string()))?;
            }
            if let Some(calls) = by_file.get(rel.as_str()) {
                for call in calls {
                    insert_call
                        .execute(rusqlite::params![
                            call.file,
                            call.caller,
                            call.line,
                            call.raw,
                            call.callee,
                        ])
                        .map_err(|error| IndexError::Db(error.to_string()))?;
                }
            }
        }
    }
    tx.commit()
        .map_err(|error| IndexError::Db(error.to_string()))?;
    Ok(report)
}

/// Open for reads: no DDL on this path, so steady-state readers never
/// invalidate each other's prepared statements.
pub fn open_readonly(db_path: &Path) -> Result<rusqlite::Connection, IndexError> {
    let conn =
        rusqlite::Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|error| IndexError::Db(error.to_string()))?;
    conn.execute_batch("PRAGMA busy_timeout=5000;")
        .map_err(|error| IndexError::Db(error.to_string()))?;
    Ok(conn)
}

/// Import specifiers per file, in indexed order: the file half of the
/// dependency graph (resolution against the file set stays
/// call-site, like the in-memory resolver).
pub fn file_imports(conn: &rusqlite::Connection) -> Result<Vec<(String, String)>, IndexError> {
    let mut statement = conn
        .prepare(
            "SELECT file_path, specifier FROM file_imports ORDER BY file_path ASC, specifier ASC",
        )
        .map_err(|error| IndexError::Db(error.to_string()))?;
    let mapped = statement
        .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get(1)?)))
        .map_err(|error| IndexError::Db(error.to_string()))?;
    let mut out = Vec::new();
    for row in mapped {
        out.push(row.map_err(|error| IndexError::Db(error.to_string()))?);
    }
    Ok(out)
}

/// Ranked lexical recall: AND-first precision, OR fallback, `-bm25`
/// scores with symbol-first weights, deterministic content-stable
/// order. Unindexable queries return empty, never match-all.
pub fn search(
    conn: &rusqlite::Connection,
    query: &str,
    limit: usize,
    filter: &SearchFilter,
) -> Result<Vec<IndexHit>, IndexError> {
    let Some(or_expr) = build_fts_match(query) else {
        return Ok(Vec::new());
    };
    let mut rungs = Vec::new();
    if let Some(and_expr) = build_fts_match_and(query) {
        if and_expr != or_expr {
            rungs.push(and_expr);
        }
    }
    rungs.push(or_expr);
    search_rungs(conn, rungs, limit, filter)
}

/// FTS `MATCH` pair from pre-grouped expansion terms: AND over
/// per-term OR-groups, flat OR fallback, CJK bigram axis carried
/// exactly like the ungrouped builders. Groups with one term recall
/// identically to the legacy shape — expansion that adds nothing
/// changes nothing.
#[must_use]
pub fn build_fts_match_groups(groups: &[Vec<String>], cjk: &[String]) -> Option<(String, String)> {
    use common_core::string::fts_quote;
    // Flood budget on the OR only: pure-frame groups leave the
    // fallback, so content words decide it; the AND keeps every
    // group, so AND-served queries replay byte-identically and a
    // prose golden that legitimately grounds question phrasing
    // never starves. Fully-filtered queries keep everything in
    // the OR (fail-open: a filter must never silence).
    let live: Vec<&Vec<String>> = {
        let kept: Vec<&Vec<String>> = groups
            .iter()
            .filter(|group| !is_filler_group(group))
            .collect();
        if kept.is_empty() {
            groups.iter().collect()
        } else {
            kept
        }
    };
    let mut group_ands = Vec::new();
    for group in groups {
        let or: Vec<String> = group.iter().map(|term| fts_quote(term)).collect();
        group_ands.push(format!(
            "{{content_text symbol_name doc}} : ({})",
            or.join(" OR ")
        ));
    }
    let mut flat: Vec<String> = Vec::new();
    for group in live {
        if group.is_empty() {
            continue;
        }
        flat.extend(group.iter().cloned());
    }
    flat.sort_unstable();
    flat.dedup();
    let mut and_expr = group_ands.join(" AND ");
    let mut or_expr = if flat.is_empty() {
        String::new()
    } else {
        let or: Vec<String> = flat.iter().map(|term| fts_quote(term)).collect();
        format!("{{content_text symbol_name doc}} : ({})", or.join(" OR "))
    };
    if !cjk.is_empty() {
        let bigram_or: Vec<String> = cjk.iter().map(|bigram| fts_quote(bigram)).collect();
        let bigram_and = bigram_or.join(" AND ");
        let bigram_or = bigram_or.join(" OR ");
        if and_expr.is_empty() {
            and_expr = format!("cjk_text : ({bigram_and})");
        } else {
            and_expr = format!("({and_expr}) OR cjk_text : ({bigram_and})");
        }
        if or_expr.is_empty() {
            or_expr = format!("cjk_text : ({bigram_or})");
        } else {
            or_expr = format!("({or_expr}) OR cjk_text : ({bigram_or})");
        }
    }
    if and_expr.is_empty() {
        return None;
    }
    Some((and_expr, or_expr))
}

/// MATCH-side filler: groups that are pure filler drop out of
/// the fallback OR; the precision AND keeps every group. The word
/// set lives in the shared string home (MATCH and gate read one
/// list, never two); group granularity stays here. A fully-
/// filtered query keeps its groups (fail-open: a filter must
/// never silence).
///
/// Whether a MATCH group carries no content: every term filler.
/// Compared lowercase — builders accept mixed-case groups.
fn is_filler_group(group: &[String]) -> bool {
    !group.is_empty()
        && group
            .iter()
            .all(|term| common_core::string::is_filler_word(term))
}

/// Ranked recall over caller-built group expressions: AND-first
/// precision, OR fallback — the same ladder as [`search`], one
/// execution path for both.
pub fn search_expanded(
    conn: &rusqlite::Connection,
    groups: &[Vec<String>],
    cjk: &[String],
    limit: usize,
    filter: &SearchFilter,
) -> Result<Vec<IndexHit>, IndexError> {
    let Some((and_expr, or_expr)) = build_fts_match_groups(groups, cjk) else {
        return Ok(Vec::new());
    };
    let mut rungs = Vec::new();
    if and_expr != or_expr {
        rungs.push(and_expr);
    }
    rungs.push(or_expr);
    search_rungs(conn, rungs, limit, filter)
}

/// Doc-confined `MATCH` pair: same grouped AND-then-flat-OR shape as
/// [`build_fts_match_groups`] but scoped to the `doc` column only, so
/// prose-grounded questions recall without exact answers starving
/// behind prose. Same filler flood budget on the OR. CJK axis rides
/// along unchanged; doc prose rarely carries CJK, so the bigram arm
/// usually contributes nothing here.
#[must_use]
pub fn build_fts_match_groups_doc(
    groups: &[Vec<String>],
    cjk: &[String],
) -> Option<(String, String)> {
    use common_core::string::fts_quote;
    let live: Vec<&Vec<String>> = {
        let kept: Vec<&Vec<String>> = groups
            .iter()
            .filter(|group| !is_filler_group(group))
            .collect();
        if kept.is_empty() {
            groups.iter().collect()
        } else {
            kept
        }
    };
    let mut group_ands = Vec::new();
    for group in groups {
        let or: Vec<String> = group.iter().map(|term| fts_quote(term)).collect();
        group_ands.push(format!("{{doc}} : ({})", or.join(" OR ")));
    }
    let mut flat: Vec<String> = Vec::new();
    for group in live {
        if group.is_empty() {
            continue;
        }
        flat.extend(group.iter().cloned());
    }
    flat.sort_unstable();
    flat.dedup();
    let mut and_expr = group_ands.join(" AND ");
    let mut or_expr = if flat.is_empty() {
        String::new()
    } else {
        let or: Vec<String> = flat.iter().map(|term| fts_quote(term)).collect();
        format!("{{doc}} : ({})", or.join(" OR "))
    };
    if !cjk.is_empty() {
        let bigram_or: Vec<String> = cjk.iter().map(|bigram| fts_quote(bigram)).collect();
        let bigram_and = bigram_or.join(" AND ");
        let bigram_or = bigram_or.join(" OR ");
        if and_expr.is_empty() {
            and_expr = format!("cjk_text : ({bigram_and})");
        } else {
            and_expr = format!("({and_expr}) OR cjk_text : ({bigram_and})");
        }
        if or_expr.is_empty() {
            or_expr = format!("cjk_text : ({bigram_or})");
        } else {
            or_expr = format!("({or_expr}) OR cjk_text : ({bigram_or})");
        }
    }
    if and_expr.is_empty() {
        return None;
    }
    Some((and_expr, or_expr))
}

/// Doc-confined recall over caller-built groups: AND-first precision,
/// OR fallback — the same ladder as [`search_expanded`], doc column
/// only, one execution path for both.
pub fn search_expanded_doc(
    conn: &rusqlite::Connection,
    groups: &[Vec<String>],
    cjk: &[String],
    limit: usize,
    filter: &SearchFilter,
) -> Result<Vec<IndexHit>, IndexError> {
    let Some((and_expr, or_expr)) = build_fts_match_groups_doc(groups, cjk) else {
        return Ok(Vec::new());
    };
    let mut rungs = Vec::new();
    if and_expr != or_expr {
        rungs.push(and_expr);
    }
    rungs.push(or_expr);
    search_rungs(conn, rungs, limit, filter)
}

/// One ordered AND-then-OR ladder over FTS expressions.
fn search_rungs(
    conn: &rusqlite::Connection,
    rungs: Vec<String>,
    limit: usize,
    filter: &SearchFilter,
) -> Result<Vec<IndexHit>, IndexError> {
    let hits = fluent_wvr::ladder::first_accept_in_order_sync(
        rungs,
        |expr| {
            let rows = search_fts_expr(conn, &expr, limit, filter)?;
            Ok(if rows.is_empty() { None } else { Some(rows) })
        },
        |_: &IndexError| false,
    )?;
    Ok(hits.unwrap_or_default())
}

/// One `MATCH` expression against the FTS table with filter pushdown.
fn search_fts_expr(
    conn: &rusqlite::Connection,
    match_expr: &str,
    limit: usize,
    filter: &SearchFilter,
) -> Result<Vec<IndexHit>, IndexError> {
    let mut sql = format!(
        "SELECT f.id, f.file_path, f.symbol_name, f.symbol_kind,
                f.start_line, f.end_line, bm25(fragments_fts, {}, {}, {}, {}) AS r
         FROM fragments_fts JOIN fragments f ON f.rowid = fragments_fts.rowid
         WHERE fragments_fts MATCH ?1",
        FTS_COLUMN_WEIGHTS[0], FTS_COLUMN_WEIGHTS[1], FTS_COLUMN_WEIGHTS[2], FTS_COLUMN_WEIGHTS[3],
    );
    let mut values: Vec<rusqlite::types::Value> =
        vec![rusqlite::types::Value::Text(match_expr.to_string())];
    let mut param = 2;
    if let Some(paths) = &filter.paths {
        if paths.is_empty() {
            sql.push_str(" AND 1 = 0");
        } else {
            let placeholders: Vec<String> = (0..paths.len())
                .map(|index| format!("?{}", param + index))
                .collect();
            let _ = write!(sql, " AND f.file_path IN ({})", placeholders.join(","));
            values.extend(
                paths
                    .iter()
                    .map(|path| rusqlite::types::Value::Text(path.clone())),
            );
            param += paths.len();
        }
    }
    // Content-stable order: ingest order and rowids must never settle
    // ties (parallel waves insert unstably), so path, span, then id.
    let _ = write!(
        sql,
        " ORDER BY r ASC, f.file_path ASC, f.start_line ASC, f.symbol_name ASC, f.id ASC LIMIT ?{param}"
    );
    values.push(rusqlite::types::Value::Integer(limit as i64));
    let mut statement = conn
        .prepare(&sql)
        .map_err(|error| IndexError::Db(error.to_string()))?;
    let rows = statement
        .query_map(rusqlite::params_from_iter(values), |row| {
            let rank: f64 = row.get(6)?;
            Ok(IndexHit {
                id: row.get(0)?,
                path: row.get(1)?,
                name: row.get(2)?,
                kind: row.get(3)?,
                start_line: row.get(4)?,
                end_line: row.get(5)?,
                score: -rank,
            })
        })
        .map_err(|error| IndexError::Db(error.to_string()))?;
    let mut hits = Vec::new();
    for row in rows {
        hits.push(row.map_err(|error| IndexError::Db(error.to_string()))?);
    }
    Ok(hits)
}

/// One envelope line: JSON plus newline, IO faults typed.
fn emit(out: &mut impl std::io::Write, value: &serde_json::Value) -> Result<(), IndexError> {
    std::io::Write::write_all(out, value.to_string().as_bytes())
        .map_err(|error| IndexError::Io(error.to_string()))?;
    std::io::Write::write_all(out, b"\n").map_err(|error| IndexError::Io(error.to_string()))?;
    Ok(())
}

/// Dump every fragment as an envelope stream: `begin`, one `result`
/// per row in dump order, then `summary` with the row count.
pub fn dump_jsonl(
    conn: &rusqlite::Connection,
    out: &mut impl std::io::Write,
) -> Result<u64, IndexError> {
    let mut statement = conn
        .prepare(
            "SELECT f.id, f.file_path, f.symbol_name, f.symbol_kind, f.start_line, f.end_line
             FROM fragments f ORDER BY f.file_path ASC, f.start_line ASC, f.id ASC",
        )
        .map_err(|error| IndexError::Db(error.to_string()))?;
    let rows = statement
        .query_map([], |row| {
            Ok(serde_json::json!({
                "id": row.get::<_, String>(0)?,
                "path": row.get::<_, String>(1)?,
                "name": row.get::<_, String>(2)?,
                "kind": row.get::<_, String>(3)?,
                "start_line": row.get::<_, i64>(4)?,
                "end_line": row.get::<_, i64>(5)?,
            }))
        })
        .map_err(|error| IndexError::Db(error.to_string()))?;
    emit(
        out,
        &serde_json::json!({"event": "begin", "index": "lodestar-fts"}),
    )?;
    let mut count = 0u64;
    for row in rows {
        let value = row.map_err(|error| IndexError::Db(error.to_string()))?;
        emit(out, &serde_json::json!({"event": "result", "row": value}))?;
        count += 1;
    }
    emit(out, &serde_json::json!({"event": "summary", "rows": count}))?;
    Ok(count)
}
