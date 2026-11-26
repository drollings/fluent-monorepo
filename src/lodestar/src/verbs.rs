//! Exact verbs over the index: symbol, callers, calls, and
//! implementations. Every verb is an exact-SQL lookup with stable
//! disambiguation ids — collisions return all matches, unknown names
//! return empty, and every claimed caller carries its verified line.

/// One definition hit: identity plus span, never line numbers alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolHit {
    /// Fragment id (`path + name + start`, content-stable).
    pub id: String,
    /// Owning file (workspace-relative).
    pub path: String,
    /// Definition name.
    pub name: String,
    /// Definition kind (`function`, `class`, `method`).
    pub kind: String,
    /// 1-based span start.
    pub start_line: u32,
    /// 1-based span end.
    pub end_line: u32,
}

/// One caller hit: who names the symbol, and exactly where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallerHit {
    /// Calling file (workspace-relative).
    pub caller_file: String,
    /// Enclosing symbol, if any.
    pub caller: Option<String>,
    /// 1-based verified call line.
    pub line: u32,
    /// Callee text as written.
    pub raw: String,
    /// Normalized callee name.
    pub callee: String,
}

/// One outgoing-call hit: what a symbol names, and exactly where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalleeHit {
    /// Calling file (workspace-relative).
    pub caller_file: String,
    /// 1-based verified call line.
    pub line: u32,
    /// Callee text as written.
    pub raw: String,
    /// Normalized callee name.
    pub callee: String,
}

/// Verb failure: SQLite faults only. Unknown names are empty results,
/// never errors — an unindexed tree fails at open, not here.
#[derive(Debug, thiserror::Error)]
pub enum VerbError {
    /// SQLite fault.
    #[error("sqlite fault: {0}")]
    Db(String),
}

impl From<rusqlite::Error> for VerbError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Db(error.to_string())
    }
}

fn symbol_hit(row: &rusqlite::Row<'_>) -> rusqlite::Result<SymbolHit> {
    Ok(SymbolHit {
        id: row.get(0)?,
        path: row.get(1)?,
        name: row.get(2)?,
        kind: row.get(3)?,
        start_line: row.get(4)?,
        end_line: row.get(5)?,
    })
}

/// Every definition with exactly this name: overloads and collisions
/// stay listed with stable ids for the caller to disambiguate.
pub fn symbol(conn: &rusqlite::Connection, name: &str) -> Result<Vec<SymbolHit>, VerbError> {
    let mut statement = conn.prepare(
        "SELECT id, file_path, symbol_name, symbol_kind, start_line, end_line
         FROM fragments WHERE symbol_name = ?1
         ORDER BY file_path ASC, start_line ASC, id ASC",
    )?;
    let rows: Vec<SymbolHit> = statement
        .query_map([name], symbol_hit)?
        .collect::<Result<Vec<SymbolHit>, _>>()?;
    Ok(rows)
}

/// One definition by fragment id, if the row survived purging.
pub fn symbol_by_id(conn: &rusqlite::Connection, id: &str) -> Result<Option<SymbolHit>, VerbError> {
    let mut statement = conn.prepare(
        "SELECT id, file_path, symbol_name, symbol_kind, start_line, end_line
         FROM fragments WHERE id = ?1",
    )?;
    let mapped = statement.query_map([id], symbol_hit)?;
    let mut rows = mapped.collect::<Result<Vec<SymbolHit>, _>>()?;
    Ok(rows.pop())
}

/// Every call site naming this symbol: file, enclosing caller, and
/// the verified line — no junk, no guessing, empty when unreferenced.
pub fn callers(conn: &rusqlite::Connection, name: &str) -> Result<Vec<CallerHit>, VerbError> {
    let mut statement = conn.prepare(
        "SELECT file_path, caller_symbol, line, raw, callee
         FROM calls WHERE callee = ?1
         ORDER BY file_path ASC, line ASC",
    )?;
    let mapped = statement.query_map([name], |row| {
        Ok(CallerHit {
            caller_file: row.get(0)?,
            caller: row.get(1)?,
            line: row.get(2)?,
            raw: row.get(3)?,
            callee: row.get(4)?,
        })
    })?;
    let rows: Vec<CallerHit> = mapped.collect::<Result<Vec<CallerHit>, _>>()?;
    Ok(rows)
}

/// Every callee a symbol names: the outgoing edge set with lines.
pub fn calls(conn: &rusqlite::Connection, name: &str) -> Result<Vec<CalleeHit>, VerbError> {
    let mut statement = conn.prepare(
        "SELECT file_path, line, raw, callee
         FROM calls WHERE caller_symbol = ?1
         ORDER BY file_path ASC, line ASC",
    )?;
    let mapped = statement.query_map([name], |row| {
        Ok(CalleeHit {
            caller_file: row.get(0)?,
            line: row.get(1)?,
            raw: row.get(2)?,
            callee: row.get(3)?,
        })
    })?;
    let rows: Vec<CalleeHit> = mapped.collect::<Result<Vec<CalleeHit>, _>>()?;
    Ok(rows)
}

/// Every method sharing this name: trait declarations stay out (they
/// are not `method` rows), implementations across files stay in.
pub fn implementations(
    conn: &rusqlite::Connection,
    name: &str,
) -> Result<Vec<SymbolHit>, VerbError> {
    let mut statement = conn.prepare(
        "SELECT id, file_path, symbol_name, symbol_kind, start_line, end_line
         FROM fragments WHERE symbol_name = ?1 AND symbol_kind = 'method'
         ORDER BY file_path ASC, start_line ASC, id ASC",
    )?;
    let mapped = statement.query_map([name], symbol_hit)?;
    let rows: Vec<SymbolHit> = mapped.collect::<Result<Vec<SymbolHit>, _>>()?;
    Ok(rows)
}
