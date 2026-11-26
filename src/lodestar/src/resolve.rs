//! Index-free resolution: exact callee matching plus file
//! dependents over the workspace graph. Pure functions over extracted
//! tables — no index open, no guessing. Dangling names resolve to
//! nothing; overloads resolve to every exact match and never pick one.

use std::collections::{BTreeMap, BTreeSet};

/// Callee of one recorded call: strip the argument list, then the last
/// `::` segment, then the last `.` segment (`path::to::sym(args)` →
/// `sym`, `lock.assert_owned()` → `assert_owned`). Receivers ride the
/// expression; the lookup below matches exactly, so longer stems
/// sharing the suffix never hit.
#[must_use]
pub(crate) fn callee_name(call: &str) -> &str {
    let bare = call.split('(').next().unwrap_or(call);
    let bare = bare.rsplit("::").next().unwrap_or(bare);
    bare.rsplit('.').next().unwrap_or(bare)
}

/// One resolved-or-not definition site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolRef {
    /// Owning file (workspace-relative).
    pub file: String,
    /// Definition name.
    pub name: String,
    /// Definition kind.
    pub kind: super::extract::SymbolKind,
    /// 1-based span start.
    pub start_line: u32,
}

/// One call site with every exact-match candidate. Empty candidates
/// mean unresolved (dangling, builtin, or macro) — recorded, never
/// guessed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallEdge {
    /// Calling file (workspace-relative).
    pub caller_file: String,
    /// Enclosing symbol, if the call sits inside one.
    pub caller: Option<String>,
    /// 1-based call line.
    pub line: u32,
    /// Callee text as written.
    pub raw: String,
    /// Normalized callee name.
    pub callee: String,
    /// Every definition the name matches exactly.
    pub candidates: Vec<SymbolRef>,
}

impl CallEdge {
    /// Candidates of one definition kind.
    #[must_use]
    pub fn resolved_kind(&self, kind: super::extract::SymbolKind) -> Vec<&SymbolRef> {
        self.candidates
            .iter()
            .filter(|candidate| candidate.kind == kind)
            .collect()
    }
}

/// Innermost symbol spanning `line`, if any.
pub(crate) fn enclosing(symbols: &[super::extract::CodeSymbol], line: u32) -> Option<String> {
    symbols
        .iter()
        .filter(|symbol| symbol.start_line <= line && line <= symbol.end_line)
        .max_by_key(|symbol| symbol.start_line)
        .map(|symbol| symbol.name.clone())
}

/// Bind every call site to all exact-name definitions, cross-module
/// included. Same name in several files resolves to all of them —
/// disambiguation picks later; this layer never does.
#[must_use]
pub fn resolve_calls(tables: &[super::extract::FileSymbols]) -> Vec<CallEdge> {
    let mut index: BTreeMap<&str, Vec<SymbolRef>> = BTreeMap::new();
    for table in tables {
        for symbol in &table.symbols {
            index
                .entry(symbol.name.as_str())
                .or_default()
                .push(SymbolRef {
                    file: table.path.clone(),
                    name: symbol.name.clone(),
                    kind: symbol.kind,
                    start_line: symbol.start_line,
                });
        }
    }
    for refs in index.values_mut() {
        refs.sort_by(|left, right| {
            left.file
                .cmp(&right.file)
                .then_with(|| left.start_line.cmp(&right.start_line))
        });
    }
    let mut edges = Vec::new();
    for table in tables {
        for call in &table.calls {
            let callee = callee_name(&call.name);
            if callee.is_empty() {
                continue;
            }
            edges.push(CallEdge {
                caller_file: table.path.clone(),
                caller: enclosing(&table.symbols, call.line),
                line: call.line,
                raw: call.name.clone(),
                callee: callee.to_string(),
                candidates: index.get(callee).cloned().unwrap_or_default(),
            });
        }
    }
    edges
}

/// Directory of a workspace-relative path (`a/b.rs` → `a/b`).
fn dir_of(path: &str) -> Vec<&str> {
    let mut parts: Vec<&str> = path.split('/').collect();
    parts.pop();
    parts.into_iter().filter(|part| !part.is_empty()).collect()
}

/// Bind one import specifier to a workspace file, if any. Rust `::`
/// paths resolve crate-absolutely (`crate`/`self`/`super` handled
/// against the importer); dotted paths resolve module-absolutely
/// with leading dots climbing from the importer directory. Longest
/// existing file prefix wins; anything else is dangling — `None`,
/// never a guess.
#[must_use]
pub fn resolve_import(spec: &str, importer: &str, files: &BTreeSet<String>) -> Option<String> {
    if spec.contains("::") {
        resolve_rust_import(spec, importer, files)
    } else {
        resolve_python_import(spec, importer, files)
    }
}

/// Rust `use` target to file: longest `a/b/...` prefix that names
/// `…​.rs` or `…/mod.rs`.
fn resolve_rust_import(spec: &str, importer: &str, files: &BTreeSet<String>) -> Option<String> {
    // Crate-absolute (`foo::bar`, `crate::foo`), file-relative
    // (`self::`, `super::` chains), or nothing resolvable.
    let root: Vec<&str> = if spec == "self"
        || spec == "super"
        || spec.starts_with("super::")
        || spec.starts_with("self::")
    {
        let mut base = dir_of(importer);
        let mut rest = spec
            .split("::")
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>();
        while rest.first() == Some(&"super") {
            rest.remove(0);
            base.pop();
        }
        if rest.first() == Some(&"self") {
            rest.remove(0);
        }
        base.into_iter().chain(rest).collect()
    } else if let Some(stripped) = spec.strip_prefix("crate::") {
        stripped
            .split("::")
            .filter(|part| !part.is_empty())
            .collect()
    } else {
        spec.split("::").filter(|part| !part.is_empty()).collect()
    };
    for width in (1..=root.len()).rev() {
        let stem = root[..width].join("/");
        if files.contains(&format!("{stem}.rs")) {
            return Some(format!("{stem}.rs"));
        }
        if files.contains(&format!("{stem}/mod.rs")) {
            return Some(format!("{stem}/mod.rs"));
        }
    }
    None
}

/// Python `import` target to file: longest `a.b.…` prefix that names
/// `…​.py` or `…/__init__.py`. Leading dots climb from the importer
/// directory (one dot stays put); a bare dot string names nothing.
fn resolve_python_import(spec: &str, importer: &str, files: &BTreeSet<String>) -> Option<String> {
    let level = spec.chars().take_while(|ch| *ch == '.').count();
    let module: Vec<&str> = spec[level..]
        .split('.')
        .filter(|part| !part.is_empty())
        .collect();
    if module.is_empty() {
        return None;
    }
    let base: Vec<&str> = if level == 0 {
        Vec::new()
    } else {
        let mut parts = dir_of(importer);
        for _ in 1..level {
            parts.pop();
        }
        parts
    };
    let full: Vec<&str> = base.into_iter().chain(module).collect();
    for width in (1..=full.len()).rev() {
        let stem = full[..width].join("/");
        if files.contains(&format!("{stem}.py")) {
            return Some(format!("{stem}.py"));
        }
        if files.contains(&format!("{stem}/__init__.py")) {
            return Some(format!("{stem}/__init__.py"));
        }
    }
    None
}

/// Impact radius of one definition or file: calling files plus
/// transitively importing files. Self-edges are not dependents.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Dependents {
    /// Files with a call resolving to the target.
    pub caller_files: Vec<String>,
    /// Files transitively importing the target file.
    pub file_dependents: Vec<String>,
}

/// Callers plus file dependents. The file graph composes the shared
/// dependency graph (register files with resolved imports, read the
/// transitive dependents); call matching scans the resolved edges.
/// Rename adoption lives elsewhere — resolution re-derives per tree,
/// so a renamed-away name simply stops resolving.
#[must_use]
pub fn dependents_of(
    tables: &[super::extract::FileSymbols],
    target_file: &str,
    target_symbol: Option<&str>,
) -> Dependents {
    let edges = resolve_calls(tables);
    let mut caller_files = BTreeSet::new();
    for edge in &edges {
        let hits = edge.candidates.iter().any(|candidate| {
            candidate.file == target_file && target_symbol.is_none_or(|name| candidate.name == name)
        });
        if hits && edge.caller_file != target_file {
            caller_files.insert(edge.caller_file.clone());
        }
    }
    let files: BTreeSet<String> = tables.iter().map(|table| table.path.clone()).collect();
    let mut graph: fluent_dag::dep_graph::DependencyGraph<String> =
        fluent_dag::dep_graph::DependencyGraph::new();
    let mut seen = BTreeSet::new();
    for table in tables {
        if !seen.insert(table.path.clone()) {
            continue;
        }
        let mut deps = BTreeSet::new();
        for spec in &table.imports {
            if let Some(resolved) = resolve_import(spec, &table.path, &files) {
                if resolved != table.path {
                    deps.insert(resolved);
                }
            }
        }
        let deps: Vec<String> = deps.into_iter().collect();
        let provides = vec![table.path.clone()];
        // Distinct nodes by the seen-set above: registration is infallible.
        let _ = graph.register(&table.path, &deps, &provides);
    }
    let mut file_dependents = graph.dependents_of(&target_file.to_string());
    file_dependents.sort_unstable();
    Dependents {
        caller_files: caller_files.into_iter().collect(),
        file_dependents,
    }
}
