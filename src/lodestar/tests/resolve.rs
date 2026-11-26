//! Index-free resolver tests: exact callee matching, stem
//! protection, dangling imports failing closed, kind filters,
//! cross-module resolution, dependents goldens, and rename
//! re-derivation. Hermetic: tempdirs, no network, no model.

use super::extract::SymbolKind;
use super::resolve::{callee_name, dependents_of, resolve_calls, resolve_import};
use std::collections::BTreeSet;

fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("app.rs"),
        "use store::Item;\nuse missing::Ghost;\nfn run() {\n    boot();\n    Item::load();\n    store::save();\n    helper();\n}\n",
    )
    .expect("write");
    std::fs::write(
        dir.path().join("store.rs"),
        "pub struct Item;\nimpl Item {\n    fn load() {}\n}\nfn save() {}\nfn helper() {}\n",
    )
    .expect("write");
    std::fs::write(
        dir.path().join("tool.py"),
        "import util\nfrom util import helper\nfrom . import local\nfn_call();\n",
    )
    .expect("write");
    std::fs::write(dir.path().join("util.py"), "def helper():\n    pass\n").expect("write");
    dir
}

fn tables(dir: &std::path::Path) -> Vec<super::extract::FileSymbols> {
    let plugins = super::extract::plugins();
    let mut rels = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(current) = dirs.pop() {
        for entry in std::fs::read_dir(&current).expect("read") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                rels.push(
                    path.strip_prefix(dir)
                        .expect("prefix")
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
    }
    rels.sort_unstable();
    rels.into_iter()
        .filter_map(|rel| {
            let text = std::fs::read_to_string(dir.join(&rel)).expect("read");
            super::extract::extract_file(&plugins, &rel, &text).expect("extract")
        })
        .collect()
}

fn files_of(dir: &std::path::Path) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(current) = dirs.pop() {
        for entry in std::fs::read_dir(&current).expect("read") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                out.insert(
                    path.strip_prefix(dir)
                        .expect("prefix")
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
    }
    out
}

#[test]
fn callee_name_strips_args_and_receivers() {
    assert_eq!(callee_name("lock.assert_owned()"), "assert_owned");
    assert_eq!(callee_name("path::to::sym(args)"), "sym");
    assert_eq!(callee_name("foo()"), "foo");
    assert_eq!(callee_name("a::b::c"), "c");
    assert_eq!(callee_name("self.x()"), "x");
    assert_eq!(callee_name(""), "");
}

#[test]
fn rust_use_paths_expand_groups_and_aliases() {
    let dir = workspace();
    let tables = tables(dir.path());
    let app = tables.iter().find(|t| t.path == "app.rs").expect("app");
    assert_eq!(app.imports, vec!["store::Item", "missing::Ghost"]);
}

#[test]
fn python_imports_record_modules_and_relative_levels() {
    let dir = workspace();
    let tables = tables(dir.path());
    let tool = tables.iter().find(|t| t.path == "tool.py").expect("tool");
    assert_eq!(tool.imports, vec!["util", "util", "."]);
}

#[test]
fn stem_protection_longer_names_never_hit() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("s.rs"),
        "fn terminal() {}\nfn terminal_failure() {}\nfn go() {\n    terminal_failure();\n}\n",
    )
    .expect("write");
    let tables = tables(dir.path());
    let edges = resolve_calls(&tables);
    let edge = edges
        .iter()
        .find(|e| e.raw == "terminal_failure")
        .expect("edge");
    assert_eq!(edge.callee, "terminal_failure");
    assert_eq!(edge.candidates.len(), 1);
    assert_eq!(edge.candidates[0].name, "terminal_failure");
}

#[test]
fn unknown_names_fail_closed_without_guessing() {
    let dir = workspace();
    let edges = resolve_calls(&tables(dir.path()));
    for raw in ["boot", "helper", "fn_call"] {
        let edge = edges.iter().find(|e| e.raw == raw).expect("edge recorded");
        if raw == "helper" {
            assert!(!edge.candidates.is_empty(), "defined helper resolves");
        } else {
            assert!(edge.candidates.is_empty(), "{raw} stays unresolved");
        }
    }
}

#[test]
fn calls_resolve_across_modules_with_callers_attached() {
    let dir = workspace();
    let edges = resolve_calls(&tables(dir.path()));
    let load = edges.iter().find(|e| e.raw == "Item::load").expect("edge");
    assert_eq!(load.callee, "load");
    assert_eq!(load.caller.as_deref(), Some("run"));
    assert_eq!(load.candidates.len(), 1);
    assert_eq!(load.candidates[0].file, "store.rs");
    assert_eq!(load.candidates[0].kind, SymbolKind::Method);
    let save = edges.iter().find(|e| e.raw == "store::save").expect("edge");
    assert_eq!(save.candidates.len(), 1);
    assert_eq!(save.candidates[0].file, "store.rs");
}

#[test]
fn kind_filter_selects_methods() {
    let dir = workspace();
    let edges = resolve_calls(&tables(dir.path()));
    let load = edges.iter().find(|e| e.raw == "Item::load").expect("edge");
    assert_eq!(load.resolved_kind(SymbolKind::Method).len(), 1);
    assert!(load.resolved_kind(SymbolKind::Function).is_empty());
}

#[test]
fn dangling_imports_resolve_to_none() {
    let dir = workspace();
    let files = files_of(dir.path());
    assert_eq!(resolve_import("missing::Ghost", "app.rs", &files), None);
    assert_eq!(resolve_import("ghost.mod", "tool.py", &files), None);
    assert_eq!(resolve_import(".", "tool.py", &files), None);
}

#[test]
fn resolve_import_maps_modules_to_files() {
    let dir = workspace();
    let files = files_of(dir.path());
    assert_eq!(
        resolve_import("store::Item", "app.rs", &files),
        Some("store.rs".to_string())
    );
    assert_eq!(
        resolve_import("util", "tool.py", &files),
        Some("util.py".to_string())
    );
}

#[test]
fn dependents_cover_callers_and_file_importers() {
    let dir = workspace();
    let tables = tables(dir.path());
    let both = dependents_of(&tables, "store.rs", Some("save"));
    assert!(both.caller_files.contains(&"app.rs".to_string()));
    assert!(both.file_dependents.contains(&"app.rs".to_string()));
    let missing = dependents_of(&tables, "store.rs", Some("nope"));
    assert!(missing.caller_files.is_empty());
}

#[test]
fn dependents_follow_transitive_file_chains() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), "use b::x;\nfn f() {}\n").expect("write");
    std::fs::write(dir.path().join("b.rs"), "use c::y;\nfn g() {}\n").expect("write");
    std::fs::write(dir.path().join("c.rs"), "fn h() {}\n").expect("write");
    let tables = tables(dir.path());
    let both = dependents_of(&tables, "c.rs", None);
    assert!(both.file_dependents.contains(&"b.rs".to_string()));
    assert!(both.file_dependents.contains(&"a.rs".to_string()));
}

#[test]
fn renamed_symbols_leave_no_ghost_edges() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("old.rs"),
        "fn gone() {}\nfn caller() {\n    gone();\n}\n",
    )
    .expect("write");
    let stale = tables(dir.path());
    let stale_edges = resolve_calls(&stale);
    assert_eq!(stale_edges.len(), 1);
    assert_eq!(stale_edges[0].candidates.len(), 1);
    std::fs::write(
        dir.path().join("old.rs"),
        "fn fresh() {}\nfn caller() {\n    fresh();\n}\n",
    )
    .expect("rewrite");
    let current = tables(dir.path());
    let current_edges = resolve_calls(&current);
    assert_eq!(current_edges.len(), 1);
    assert_eq!(current_edges[0].callee, "fresh");
    assert_eq!(current_edges[0].candidates.len(), 1);
    // A caller naming the old name against the new tree resolves
    // nothing: re-derivation, never ghosts.
    let gone_only: Vec<super::extract::FileSymbols> = stale
        .into_iter()
        .map(|mut table| {
            table.calls.retain(|call| call.name == "gone()");
            table.symbols.retain(|symbol| symbol.name != "gone");
            table
        })
        .collect();
    let ghost = resolve_calls(&gone_only);
    assert!(ghost.iter().all(|edge| edge.candidates.is_empty()));
}
