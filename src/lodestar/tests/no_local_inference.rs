//! Inference-boundary tests: lodestar sources never reference local
//! weight execution (ONNX/GGUF/llama backends, embedding providers,
//! tokenizers), and neither manifest opts into them. The OpenAI-
//! compatible remote endpoint is the only inference path, so any
//! local-backend reference fails here first. Hermetic: reads the
//! tree, never the network.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Bare tokens that only appear beside local weight execution.
/// `fluent_llm` is deliberately absent: its decision client drives
/// the remote decision role over HTTP — the same class as the
/// OpenAI-compatible endpoint, never local weights. The backends
/// below (ONNX/GGUF/llama, embedding providers, tokenizers) stay
/// banned unconditionally.
const FORBIDDEN_TOKENS: &[&str] = &[
    "onnx",
    "gguf",
    "llama",
    "embeddingprovider",
    "tokenizers",
    "candle",
    "tract",
];

/// Split one line into lowercase alphanumeric tokens for exact match.
fn tokens(line: &str) -> Vec<String> {
    line.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|token| !token.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn crate_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn source_dirs() -> Vec<PathBuf> {
    let root = crate_root();
    let workspace_src = root
        .ancestors()
        .nth(1)
        .expect("crate sits one level under the workspace src dir")
        .to_path_buf();
    let dirs = vec![
        root.join("src"),
        workspace_src.join("bin").join("lodestar").join("src"),
    ];
    for dir in &dirs {
        assert!(
            dir.is_dir(),
            "expected lodestar source dir: {}",
            dir.display()
        );
    }
    dirs
}

fn rust_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(rust_files(&path));
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
            out.push(path);
        }
    }
    out
}

#[test]
fn sources_never_reference_local_weight_execution() {
    let mut offenders = Vec::new();
    for dir in source_dirs() {
        for path in rust_files(&dir) {
            let text = std::fs::read_to_string(&path).expect("read lodestar source");
            for (index, line) in text.lines().enumerate() {
                let hits: Vec<&str> = tokens(line)
                    .iter()
                    .filter_map(|token| {
                        FORBIDDEN_TOKENS
                            .iter()
                            .find(|banned| *banned == token)
                            .copied()
                    })
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                if !hits.is_empty() {
                    offenders.push(format!("{}:{}: {hits:?}", path.display(), index + 1));
                }
            }
        }
    }
    assert!(offenders.is_empty(), "local-inference leaks: {offenders:?}");
}

#[test]
fn manifests_never_opt_into_local_inference() {
    let root = crate_root();
    let workspace_src = root
        .ancestors()
        .nth(1)
        .expect("crate sits one level under the workspace src dir")
        .to_path_buf();
    let manifests = vec![
        root.join("Cargo.toml"),
        workspace_src
            .join("bin")
            .join("lodestar")
            .join("Cargo.toml"),
    ];
    // The decision-role client below is remote inference over
    // HTTP (same class as the OpenAI-compatible endpoint), never
    // local weights: local backends stay banned, this one is
    // allow-listed by user direction with the reasoning above.
    let forbidden_deps = [
        "fluent-onnx",
        "ort",
        "tokenizers",
        "candle",
        "tract",
        "gguf",
    ];
    let mut offenders = Vec::new();
    for manifest in &manifests {
        let text = std::fs::read_to_string(manifest).expect("read lodestar manifest");
        for (index, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            let declares = forbidden_deps.iter().any(|dep| {
                trimmed
                    .strip_prefix(dep)
                    .is_some_and(|rest| rest.starts_with(['=', ' ']))
            });
            if trimmed.contains("local-inference") || declares {
                offenders.push(format!("{}:{}: {trimmed}", manifest.display(), index + 1));
            }
        }
    }
    assert!(offenders.is_empty(), "local-inference deps: {offenders:?}");
}
