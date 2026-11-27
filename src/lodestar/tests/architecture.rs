//! Module-map coverage: every `pub mod` in the crate root must be
//! named in `doc/lodestar/ARCHITECTURE.md`. The map is the
//! no-reimplementation index — an unmapped module is invisible to
//! assistants and rots. Hermetic: reads the tree, never the network.

use std::path::PathBuf;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crate sits two levels under the workspace root")
        .to_path_buf()
}

fn crate_modules() -> Vec<String> {
    let lib = std::fs::read_to_string(
        workspace_root().join("src/lodestar/src/lib.rs"),
    )
    .expect("lib.rs reads");
    lib.lines()
        .filter_map(|line| {
            let line = line.trim();
            line.strip_prefix("pub mod ")
                .and_then(|rest| rest.strip_suffix(';'))
                .map(str::to_string)
        })
        .collect()
}

fn documented_modules() -> Vec<String> {
    let doc = std::fs::read_to_string(
        workspace_root().join("doc/lodestar/ARCHITECTURE.md"),
    )
    .expect("ARCHITECTURE.md reads");
    doc.lines()
        .filter_map(|line| {
            let line = line.trim();
            if !line.starts_with("| `") {
                return None;
            }
            let second: Vec<&str> = line.split('`').collect();
            second.get(1).and_then(|name| {
                name.strip_suffix(".rs").map(str::to_string)
            })
        })
        .collect()
}

#[test]
fn every_crate_module_is_named_in_architecture() {
    let documented = documented_modules();
    let mut missing = Vec::new();
    for module in crate_modules() {
        if !documented.iter().any(|name| name == &module) {
            missing.push(module);
        }
    }
    assert!(
        missing.is_empty(),
        "modules missing from the ARCHITECTURE map: {missing:?}"
    );
}
