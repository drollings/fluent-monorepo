//! Headless graph facades over the synced index: module discovery
//! and call webs as versioned JSON values. One facade feeds both
//! frontends (terminal JSONL, graphical panes) — never two derivations.

use std::collections::{BTreeMap, BTreeSet};

/// Version tag on every module-graph document (stable machine contract).
pub const MODULE_GRAPH_SCHEMA: &str = "lodestar.module-graph/1";
/// Version tag on every call-web document (stable machine contract).
pub const CALL_WEB_SCHEMA: &str = "lodestar.call-web/1";
/// Deepest web expansion served (bounded work, refused with a reason).
pub const MAX_CALL_DEPTH: u32 = 8;

/// One file node: identity plus symbol count and content hash.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ModuleNode {
    /// Workspace-relative file path.
    pub path: String,
    /// Definitions recorded in this file.
    pub symbols: usize,
    /// Content hash from the files table (viewer cache key).
    pub hash: String,
}

/// One import edge: resolved target, or `None` when dangling —
/// unresolved imports stay visible, never dropped.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ModuleEdge {
    /// Importing file.
    pub from: String,
    /// Resolved file, if the specifier binds.
    pub to: Option<String>,
    /// Import specifier as written.
    pub specifier: String,
}

/// Module discovery graph: every file, every import edge.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ModuleGraph {
    /// Schema tag (see `MODULE_GRAPH_SCHEMA`).
    pub schema: String,
    /// Files sorted by path.
    pub nodes: Vec<ModuleNode>,
    /// Edges sorted by (from, specifier).
    pub edges: Vec<ModuleEdge>,
}

/// One symbol node in a call web.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CallNode {
    /// Fragment id (content-stable).
    pub id: String,
    /// Owning file (workspace-relative).
    pub path: String,
    /// Definition name.
    pub name: String,
    /// Definition kind.
    pub kind: String,
    /// 1-based span start.
    pub start_line: u32,
    /// 1-based span end.
    pub end_line: u32,
}

/// One call edge: site plus resolved endpoints where exact.
/// Ambiguous or external names resolve to `None` — never a guess.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CallEdge {
    /// Calling symbol id, if the site sits inside a definition.
    pub caller_id: Option<String>,
    /// Calling file (workspace-relative).
    pub caller_file: String,
    /// 1-based verified call line.
    pub line: u32,
    /// Callee name as normalized at the call site.
    pub callee: String,
    /// Called symbol id, when exactly one definition binds.
    pub callee_id: Option<String>,
}

/// Call web around one focus symbol, expanded both directions.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CallWeb {
    /// Schema tag (see `CALL_WEB_SCHEMA`).
    pub schema: String,
    /// Asked focus name (verbatim).
    pub focus: String,
    /// Served expansion depth.
    pub depth: u32,
    /// Symbols sorted by (path, start, id).
    pub nodes: Vec<CallNode>,
    /// Edges sorted by (caller file, line, callee).
    pub edges: Vec<CallEdge>,
}

/// Graph failure: SQLite faults, or depth beyond the served cap.
/// Unknown names are empty webs, never errors.
#[derive(Debug, thiserror::Error)]
pub enum GraphError {
    /// SQLite fault.
    #[error("sqlite fault: {0}")]
    Db(String),
    /// Depth beyond the served cap.
    #[error("depth {0} exceeds the {1} hop cap")]
    Depth(u32, u32),
}

impl From<rusqlite::Error> for GraphError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Db(error.to_string())
    }
}

impl From<super::verbs::VerbError> for GraphError {
    fn from(error: super::verbs::VerbError) -> Self {
        Self::Db(error.to_string())
    }
}

/// Every file plus every import edge, resolved through the same
/// import binding the serving path uses. Dangling specifiers keep
/// their edge with a null target — fail-closed visibility.
pub fn module_graph(conn: &rusqlite::Connection) -> Result<ModuleGraph, GraphError> {
    let mut files: BTreeMap<String, String> = BTreeMap::new();
    {
        let mut statement = conn.prepare("SELECT path, hash FROM files ORDER BY path ASC")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (path, hash) = row?;
            files.insert(path, hash);
        }
    }
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    {
        let mut statement =
            conn.prepare("SELECT file_path, COUNT(*) FROM fragments GROUP BY file_path")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, usize>(1)?))
        })?;
        for row in rows {
            let (path, count) = row?;
            counts.insert(path, count);
        }
    }
    let nodes: Vec<ModuleNode> = files
        .iter()
        .map(|(path, hash)| ModuleNode {
            path: path.clone(),
            symbols: counts.get(path).copied().unwrap_or(0),
            hash: hash.clone(),
        })
        .collect();
    let known: BTreeSet<String> = files.into_keys().collect();
    let imports =
        super::index::file_imports(conn).map_err(|error| GraphError::Db(error.to_string()))?;
    let mut edges: Vec<ModuleEdge> = imports
        .into_iter()
        .map(|(from, specifier)| {
            let to = super::resolve::resolve_import(&specifier, &from, &known)
                .filter(|target| target != &from);
            ModuleEdge {
                from,
                to,
                specifier,
            }
        })
        .collect();
    edges.sort_by(|a, b| {
        (&a.from, &a.specifier)
            .cmp(&(&b.from, &b.specifier))
            .then_with(|| a.to.cmp(&b.to))
    });
    Ok(ModuleGraph {
        schema: MODULE_GRAPH_SCHEMA.to_string(),
        nodes,
        edges,
    })
}

/// Exactly one definition for an ambiguous-tolerant lookup: two or
/// zero matches bind nothing — the edge stays unresolved by design.
fn single_id(conn: &rusqlite::Connection, name: &str) -> Result<Option<String>, GraphError> {
    let hits = super::verbs::symbol(conn, name)?;
    if hits.len() == 1 {
        Ok(hits.into_iter().next().map(|hit| hit.id))
    } else {
        Ok(None)
    }
}

/// Call web around `focus`, expanded `depth` hops both directions
/// (callers and callees). Unknown or empty focus serves empty —
/// the verb doctrine holds for graphs too.
pub fn call_web(
    conn: &rusqlite::Connection,
    focus: &str,
    depth: u32,
) -> Result<CallWeb, GraphError> {
    if depth > MAX_CALL_DEPTH {
        return Err(GraphError::Depth(depth, MAX_CALL_DEPTH));
    }
    let empty = CallWeb {
        schema: CALL_WEB_SCHEMA.to_string(),
        focus: focus.to_string(),
        depth,
        nodes: Vec::new(),
        edges: Vec::new(),
    };
    if focus.trim().is_empty() {
        return Ok(empty);
    }
    let mut nodes: BTreeMap<String, CallNode> = BTreeMap::new();
    for hit in super::verbs::symbol(conn, focus)? {
        nodes.entry(hit.id.clone()).or_insert(CallNode {
            id: hit.id,
            path: hit.path,
            name: hit.name,
            kind: hit.kind,
            start_line: hit.start_line,
            end_line: hit.end_line,
        });
    }
    let mut seen_names: BTreeSet<String> = BTreeSet::new();
    let mut edges: BTreeMap<(String, u32, String), CallEdge> = BTreeMap::new();
    let mut frontier = vec![focus.to_string()];
    seen_names.insert(focus.to_string());
    for _ in 0..depth {
        let mut next: Vec<String> = Vec::new();
        for name in &frontier {
            let self_id = single_id(conn, name)?;
            for hit in super::verbs::symbol(conn, name)? {
                nodes.entry(hit.id.clone()).or_insert(CallNode {
                    id: hit.id,
                    path: hit.path,
                    name: hit.name,
                    kind: hit.kind,
                    start_line: hit.start_line,
                    end_line: hit.end_line,
                });
            }
            for caller in super::verbs::callers(conn, name)? {
                let caller_id = match &caller.caller {
                    Some(name) => single_id(conn, name)?,
                    None => None,
                };
                if let Some(name) = &caller.caller {
                    if seen_names.insert(name.clone()) {
                        next.push(name.clone());
                    }
                }
                edges
                    .entry((
                        caller.caller_file.clone(),
                        caller.line,
                        caller.callee.clone(),
                    ))
                    .or_insert(CallEdge {
                        caller_id,
                        caller_file: caller.caller_file,
                        line: caller.line,
                        callee: caller.callee,
                        callee_id: self_id.clone(),
                    });
            }
            for callee in super::verbs::calls(conn, name)? {
                if seen_names.insert(callee.callee.clone()) {
                    next.push(callee.callee.clone());
                }
                let callee_id = single_id(conn, &callee.callee)?;
                edges
                    .entry((
                        callee.caller_file.clone(),
                        callee.line,
                        callee.callee.clone(),
                    ))
                    .or_insert(CallEdge {
                        caller_id: self_id.clone(),
                        caller_file: callee.caller_file,
                        line: callee.line,
                        callee: callee.callee,
                        callee_id,
                    });
            }
        }
        frontier = next;
    }
    // One final def pass: names discovered on the last hop join as
    // nodes without expanding further — depth counts edge hops,
    // and every endpoint of a served edge is a served node.
    for name in &frontier {
        for hit in super::verbs::symbol(conn, name)? {
            nodes.entry(hit.id.clone()).or_insert(CallNode {
                id: hit.id,
                path: hit.path,
                name: hit.name,
                kind: hit.kind,
                start_line: hit.start_line,
                end_line: hit.end_line,
            });
        }
    }
    let mut nodes: Vec<CallNode> = nodes.into_values().collect();
    nodes.sort_by(|a, b| (&a.path, a.start_line, &a.id).cmp(&(&b.path, b.start_line, &b.id)));
    let mut edges: Vec<CallEdge> = edges.into_values().collect();
    edges.sort_by(|a, b| {
        (&a.caller_file, a.line, &a.callee).cmp(&(&b.caller_file, b.line, &b.callee))
    });
    Ok(CallWeb {
        schema: CALL_WEB_SCHEMA.to_string(),
        focus: focus.to_string(),
        depth,
        nodes,
        edges,
    })
}
