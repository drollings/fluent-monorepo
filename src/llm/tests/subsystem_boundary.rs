//! Subsystem-boundary guard.
//!
//! `fluent-llm` is a distribution facade over three owned subsystems:
//! `decision` policy, inference payload (`embeddings`/`gguf`/`remote`),
//! and distribution (`artifact`/`artifact_*` + `protocol` + `client`).
//! This test forbids lateral imports between them; every subsystem may
//! still use the shared leaves (`cache`, `url`, `anonymize`,
//! `pii_patterns`, `protocol`, `bounds`, `neutral`, `tool`, `surface`,
//! `metadata`, `openai`, `parse`). Source grep over `src/llm/src` in the
//! style of `no_domain_imports.rs` so a new cross-subsystem `use` fails
//! this gate without needing trybuild. Verified zero hits on the current
//! tree before these assertions were pinned.

use std::path::{Path, PathBuf};

/// True when an intra-crate `use` line reaches a forbidden subsystem
/// module. A `banned` entry ending in `_` (i.e. `artifact_`) matches both
/// the `artifact.rs` root and every `artifact_*` sibling.
fn hits_in_line(line: &str, forbidden: &[&str]) -> bool {
    let t = line.trim_start();
    // Skip comments and doc examples.
    if t.starts_with("//") || t.starts_with("///") || t.starts_with("//!") || t.starts_with('*') {
        return false;
    }
    let rest = match t
        .strip_prefix("pub use ")
        .or_else(|| t.strip_prefix("use "))
    {
        Some(r) => r.trim(),
        None => return false,
    };
    // Intra-crate paths only; external crates are another gate's concern.
    // `super::` from a subsystem file reaches either the subsystem root
    // (sibling ref, whose head is never forbidden here) or the crate
    // root (a lateral import, caught by the head check below).
    let path = if let Some(after) = rest.strip_prefix("crate::") {
        after
    } else if let Some(after) = rest.strip_prefix("super::") {
        after
    } else {
        return false;
    };
    // Inspect the head segment: `foo::{...}` / `foo::Bar` / `foo;`.
    let head = path
        .split([':', ';', ' ', '{', ','])
        .next()
        .unwrap_or("")
        .trim();
    forbidden.iter().any(|banned| {
        if let Some(root) = banned.strip_suffix('_') {
            head == root || head.starts_with(*banned)
        } else {
            head == *banned
        }
    })
}

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(dir).expect("read_dir");
    for entry in entries {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.is_dir() {
            rs_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn check_files(files: &[PathBuf], forbidden: &[&str], label: &str) -> Vec<String> {
    let mut hits = Vec::new();
    for f in files {
        let content = std::fs::read_to_string(f).expect("read rs file");
        for (i, line) in content.lines().enumerate() {
            if hits_in_line(line, forbidden) {
                hits.push(format!(
                    "{}:{}: [{label}] lateral `{}`",
                    f.display(),
                    i + 1,
                    line.trim()
                ));
            }
        }
    }
    hits
}

fn files_in(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    rs_files(dir, &mut out);
    out.sort();
    out
}

#[test]
fn subsystem_boundaries_hold() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let src = manifest.join("src");

    // decision/* must not reach into payload or distribution internals.
    let decision_forbidden = [
        "embeddings",
        "gguf",
        "remote",
        "artifact_",
        "runtime",
        "grants",
    ];
    // embeddings.rs must not reach back into policy/distribution/decomposer.
    let embeddings_forbidden = ["decision", "artifact_", "decomposer"];
    // artifact_*.rs must not reach into policy/payload/decomposer.
    let artifact_forbidden = ["decision", "embeddings", "decomposer"];

    let mut hits = Vec::new();
    hits.extend(check_files(
        &files_in(&src.join("decision")),
        &decision_forbidden,
        "decision",
    ));
    hits.extend(check_files(
        &[src.join("embeddings.rs")],
        &embeddings_forbidden,
        "embeddings",
    ));
    let artifact_files: Vec<PathBuf> = files_in(&src)
        .into_iter()
        .filter(|p| {
            p.file_name().is_some_and(|n| {
                let n = n.to_string_lossy();
                n == "artifact.rs" || n.starts_with("artifact_")
            })
        })
        .collect();
    assert!(
        !artifact_files.is_empty(),
        "expected artifact*.rs files under {}",
        src.display()
    );
    hits.extend(check_files(
        &artifact_files,
        &artifact_forbidden,
        "artifact",
    ));

    assert!(
        hits.is_empty(),
        "illegal cross-subsystem imports in fluent-llm:\n{}",
        hits.join("\n")
    );
}
