//! Import-boundary gate: `fluent-mcp` depends on `common-core`
//! (foundation) plus `fluent-wvr`, `fluent-concurrency`, `fluent-llm`
//! (+ std/third-party). It must never import `guidance`, `router`,
//! `vector-search`, or any other domain crate — the guidance adapter
//! lives in the guidance tree, never here. Source-grep test over
//! `src/fluent-mcp/src` so a future `use guidance_core::…` fails
//! here without needing trybuild.

use std::path::{Path, PathBuf};

/// Crate-name stems forbidden in `use` heads inside fluent-mcp.
const FORBIDDEN: &[&str] = &[
    "router",
    "coral",
    "coral_context",
    "guidance",
    "guidance_core",
    "fluent_concept",
    "fluent_types",
    "fluent_db",
    "fluent_router",
    "concept",
    "rdf",
    "spacy",
    "spacy_rs",
    "wasm_ipc",
    "vector_search",
    "fluent_knowledge",
    "memory_plugin",
    "fluent_egui",
    "fluent_onnx",
    "dag",
    "fluent_dag",
];

fn is_forbidden_use(line: &str) -> Option<String> {
    let t = line.trim_start();
    if t.starts_with("//") || t.starts_with("///") || t.starts_with("//!") || t.starts_with('*') {
        return None;
    }
    let rest = t
        .strip_prefix("pub use ")
        .or_else(|| t.strip_prefix("use "))?;
    let head = rest.split([':', ';', ' ', '{']).next().unwrap_or("").trim();
    let all: Vec<&str> = FORBIDDEN.iter().copied().chain(["fluent_mcp"]).collect();
    if all.contains(&head) {
        Some(head.to_string())
    } else {
        None
    }
}

/// Fully-qualified domain paths in bodies (`guidance_core::…` outside
/// `use` heads and comments): the same boundary, one gate.
fn is_forbidden_path(line: &str) -> Option<String> {
    let t = line.trim_start();
    if t.starts_with("//") || t.starts_with("///") || t.starts_with("//!") || t.starts_with('*') {
        return None;
    }
    FORBIDDEN
        .iter()
        .find(|name| line.contains(&format!("{name}::")))
        .map(ToString::to_string)
}

fn crate_src() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

#[test]
fn no_domain_imports_in_fluent_mcp() {
    let root = crate_src();
    let mut stack = vec![root];
    let mut hits = Vec::new();
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read src") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let content = std::fs::read_to_string(&path).expect("read rs");
                for (index, line) in content.lines().enumerate() {
                    if let Some(head) = is_forbidden_use(line) {
                        hits.push(format!("{}:{} uses {head}", path.display(), index + 1));
                    }
                    if let Some(head) = is_forbidden_path(line) {
                        hits.push(format!(
                            "{}:{} references {head}::",
                            path.display(),
                            index + 1
                        ));
                    }
                }
            }
        }
    }
    assert!(
        hits.is_empty(),
        "domain import into fluent-mcp (adapter belongs in the guidance tree):\n{}",
        hits.join("\n")
    );
}

#[test]
fn manifest_declares_only_allowed_direct_deps() {
    // The dependency contract, checked as data: `common-core` as
    // foundation plus the three shared crates plus std/third-party.
    // A new direct dep fails here and forces an explicit contract
    // update (the mechanism working as designed — M15 amended the
    // M4 three-crate contract here, naming `common-core` explicitly).
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))
        .expect("read manifest");
    let allowed = [
        "common-core",
        "fluent-wvr",
        "fluent-concurrency",
        "fluent-llm",
        "serde",
        "serde_json",
        "tokio",
        "thiserror",
        "tempfile",
    ];
    let mut deps = Vec::new();
    let mut in_deps = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_deps = trimmed == "[dependencies]" || trimmed == "[dev-dependencies]";
            continue;
        }
        if in_deps
            && !trimmed.is_empty()
            && !trimmed.starts_with('#')
            && let Some(name) = trimmed.split([' ', '=']).next()
        {
            let name = name.trim();
            if !name.is_empty() {
                deps.push(name.to_string());
            }
        }
    }
    // dev-deps tempfile is harness-only; everything else must be allowed.
    for dep in &deps {
        assert!(
            allowed.contains(&dep.as_str()),
            "direct dep {dep:?} is outside the fluent-mcp contract"
        );
    }
    for required in [
        "common-core",
        "fluent-wvr",
        "fluent-concurrency",
        "fluent-llm",
    ] {
        assert!(
            deps.iter().any(|d| d == required),
            "contract requires direct dep {required}"
        );
    }
}
