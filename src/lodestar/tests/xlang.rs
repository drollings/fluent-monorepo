//! Cross-language identity goldens: same-name symbols across Rust
//! and Python resolve together through the shared global name
//! index — no per-language partitioning anywhere in resolution.
//! Fuzzy cross-language identity (inflections, case conventions)
//! stays deliberately unbuilt: the rule engine provably does not
//! converge the pairs (M13 probe), and merging without a labeled
//! calibration set would be guessing. See the DEFER entry.

use std::collections::BTreeSet;

fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("loader.rs"),
        "fn load() {}\nfn run() {\n    load();\n}\n",
    )
    .expect("write");
    std::fs::write(
        dir.path().join("loader.py"),
        "def load():\n    pass\ndef run():\n    load()\n",
    )
    .expect("write");
    dir
}

fn tables(dir: &std::path::Path) -> Vec<super::extract::FileSymbols> {
    let plugins = super::extract::plugins();
    let mut rels = vec!["loader.rs".to_string(), "loader.py".to_string()];
    rels.sort_unstable();
    rels.into_iter()
        .filter_map(|rel| {
            let text = std::fs::read_to_string(dir.join(&rel)).expect("read");
            super::extract::extract_file(&plugins, &rel, &text).expect("extract")
        })
        .collect()
}

#[test]
fn same_name_resolves_across_languages() {
    let dir = workspace();
    let tables = tables(dir.path());
    let edges = super::resolve::resolve_calls(&tables);
    let loads: Vec<&super::resolve::CallEdge> =
        edges.iter().filter(|edge| edge.callee == "load").collect();
    assert_eq!(loads.len(), 2, "both call sites recorded");
    for edge in &loads {
        let files: BTreeSet<&str> = edge
            .candidates
            .iter()
            .map(|candidate| candidate.file.as_str())
            .collect();
        assert_eq!(
            files,
            BTreeSet::from(["loader.rs", "loader.py"]),
            "one node across both languages, no per-language partition"
        );
    }
    let callers: BTreeSet<String> = loads
        .iter()
        .filter_map(|edge| edge.caller.clone())
        .collect();
    assert_eq!(callers, BTreeSet::from(["run".to_string()]));
}

#[test]
fn dependents_span_languages() {
    let dir = workspace();
    let tables = tables(dir.path());
    let both = super::resolve::dependents_of(&tables, "loader.rs", Some("load"));
    assert!(both.caller_files.contains(&"loader.py".to_string()));
    let both = super::resolve::dependents_of(&tables, "loader.py", Some("load"));
    assert!(both.caller_files.contains(&"loader.rs".to_string()));
}
