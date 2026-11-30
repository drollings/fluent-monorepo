//! Boundary guards: single homes for the embedding contract, math kernels,
//! and key functions — plus the dependency directions around them.
//!
//! `search-vector::embed` owns the provider contract; `fluent-llm` re-exports
//! it (`pub use`, never `pub trait` / `pub struct`) as a compatibility shim.
//! Scalar kernels live in `vector-math`, top-K in `common-core::score`, the
//! content key in `common-core::hash`. A second definition anywhere else is a
//! boundary violation, not a shortcut. The one grandfathered exception is
//! the guidance agreement-harness arm (`concept_vector.rs`), pinned by path
//! so it can neither spread nor hide.

use std::path::{Path, PathBuf};

/// (definition needle, the single file it must live in).
const SINGLE_HOMES: &[(&str, &str)] = &[
    ("pub trait EmbeddingProvider", "search-vector/src/embed.rs"),
    (
        "pub struct CachedEmbeddingProvider",
        "search-vector/src/embed.rs",
    ),
    ("pub struct BatchEmbedding", "search-vector/src/embed.rs"),
    ("pub fn top_k_by_score", "common-core/src/score.rs"),
    ("pub fn content_hash_with_model", "common-core/src/hash.rs"),
];

/// `pub fn cosine_similarity*` allow-list by file: the leaf kernels, the one
/// struct wrapper that delegates to the leaf, and the grandfathered guidance
/// agreement-harness arm (exact `cosine_similarity(`, documented below —
/// new code composes the kernel, never this arm).
const COSINE_KERNEL_FILES: &[&str] = &[
    "vector-math/src/lib.rs",
    "search-vector/src/math.rs",
];
// (The `guidance/src/query/concept_vector.rs` kernel moved with its crate
// to /opt/src/rust/guidance; the contract now covers the crates that stay.)

/// `fluent_db::` paths `search-vector/src/embed.rs` may name: generic row
/// ops only (connection lifecycle, opaque blob rows, error type). Anything
/// else is an embedding type leaking across the seam.
const EMBED_DB_ROW_OPS: &[&str] = &[
    "fluent_db::store::SqliteStore",
    "fluent_db::embedding_cache::",
    "fluent_db::error::DbError",
];

/// Runtime tokens that must never appear in the contract file: the trait is
/// sync-first, so `embed.rs` names no executor, pool, channel, or bridge.
/// (`async_trait` the macro is syntax, not a runtime, and is allowed.)
const CONTRACT_FORBIDDEN_RUNTIME: &[&str] = &[
    "tokio",
    "crossbeam",
    "rayon",
    "block_in_place",
    "block_on",
    "spawn",
    "async_std",
];

/// Embedding-vocabulary tokens that must never appear in `fluent-db`
/// sources (either crate would then depend on the other's domain).
const EMBED_TOKENS: &[&str] = &[
    "search_vector",
    "EmbeddingProvider",
    "BatchEmbedding",
    "EmbeddingError",
    "CachedEmbeddingProvider",
    "EmbeddingStore",
    "MemoryEmbeddingStore",
    "NoopEmbedding",
    "SqliteEmbeddingStore",
    "EmbeddingContentKey",
    "QuantizedEmbedding",
];

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(dir).expect("read_dir src tree");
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

/// True for lines the guards read: skips comments and doc examples so prose
/// about a home never trips its own guard.
fn is_code_line(line: &str) -> bool {
    let t = line.trim_start();
    !(t.starts_with("//") || t.starts_with("///") || t.starts_with("//!") || t.starts_with('*'))
}

/// True when a code line defines `needle` (a `pub` definition head).
fn defines(line: &str, needle: &str) -> bool {
    is_code_line(line) && line.trim_start().starts_with(needle)
}

/// Lexically normalized components (`..` resolved) so a path cannot hide or
/// fake its crate directory.
fn normalized_components(path: &Path) -> Vec<String> {
    let mut norm: Vec<String> = Vec::new();
    for c in path.components() {
        use std::path::Component;
        match c {
            Component::ParentDir => {
                norm.pop();
            }
            Component::CurDir => {}
            _ => norm.push(c.as_os_str().to_string_lossy().into_owned()),
        }
    }
    norm
}

/// True for files inside `src/llm/` (the re-export owner). Component-exact:
/// `wasm-llm-tools` is a consumer.
fn under_src_llm(path: &Path) -> bool {
    normalized_components(path)
        .windows(2)
        .any(|w| w[0] == "src" && w[1] == "llm")
}

/// True for files inside `src/db/` (the generic store owner).
fn under_src_db(path: &Path) -> bool {
    normalized_components(path)
        .windows(2)
        .any(|w| w[0] == "src" && w[1] == "db")
}

fn definition_sites(root: &Path, needle: &str) -> Vec<String> {
    let mut files = Vec::new();
    rs_files(root, &mut files);
    let mut hits = Vec::new();
    for f in files {
        let Ok(content) = std::fs::read_to_string(&f) else {
            continue;
        };
        for (i, line) in content.lines().enumerate() {
            if defines(line, needle) {
                hits.push(format!("{}:{}: {}", f.display(), i + 1, line.trim()));
            }
        }
    }
    hits.sort();
    hits
}

fn src_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

#[test]
fn unified_contract_has_single_home() {
    let root = src_root();
    for (needle, home) in SINGLE_HOMES {
        let sites = definition_sites(&root, needle);
        assert_eq!(
            sites.len(),
            1,
            "exactly one `{needle}` must exist in src/:\n{}",
            sites.join("\n")
        );
        assert!(
            sites[0].contains(home),
            "`{needle}` must live in {home}, got:\n{}",
            sites[0]
        );
    }
}

#[test]
fn cosine_kernels_have_no_second_home() {
    let root = src_root();
    let mut files = Vec::new();
    rs_files(&root, &mut files);
    let mut hits: Vec<String> = Vec::new();
    for f in files {
        let Ok(content) = std::fs::read_to_string(&f) else {
            continue;
        };
        for (i, line) in content.lines().enumerate() {
            if defines(line, "pub fn cosine_similarity") {
                hits.push(format!("{}:{}: {}", f.display(), i + 1, line.trim()));
            }
        }
    }
    hits.sort();
    let mut hit_files: Vec<String> = hits
        .iter()
        .map(|h| normalized_components(Path::new(h.split(':').next().unwrap_or(""))).join("/"))
        .collect();
    hit_files.sort();
    hit_files.dedup();
    let mut expected: Vec<String> = COSINE_KERNEL_FILES
        .iter()
        .map(ToString::to_string)
        .collect();
    // Compare by suffix: the walk root may render absolute or joined paths.
    let suffixes: Vec<String> = hit_files
        .iter()
        .map(|p| {
            COSINE_KERNEL_FILES
                .iter()
                .find(|home| p.ends_with(*home))
                .map_or_else(|| p.clone(), ToString::to_string)
        })
        .collect();
    expected.sort();
    let mut suffixes = suffixes;
    suffixes.sort();
    assert_eq!(
        suffixes,
        expected,
        "pub cosine definitions must live exactly in {expected:?}, got:\n{}",
        hits.join("\n")
    );
}

#[test]
fn embed_uses_only_generic_fluent_db_row_ops() {
    let embed = src_root().join("search-vector/src/embed.rs");
    let content = std::fs::read_to_string(&embed).expect("read embed.rs");
    let mut hits = Vec::new();
    for (i, line) in content.lines().enumerate() {
        if !is_code_line(line) || !line.contains("fluent_db::") {
            continue;
        }
        if !EMBED_DB_ROW_OPS.iter().any(|op| line.contains(op)) {
            hits.push(format!("{}:{}: {}", embed.display(), i + 1, line.trim()));
        }
    }
    assert!(
        hits.is_empty(),
        "`search-vector/src/embed.rs` may name only generic fluent-db row ops:\n{}",
        hits.join("\n")
    );
}

#[test]
fn no_embedding_types_leak_into_fluent_db() {
    let root = src_root();
    let mut files = Vec::new();
    rs_files(&root, &mut files);
    let mut hits = Vec::new();
    for f in files {
        if !under_src_db(&f) {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&f) else {
            continue;
        };
        for (i, line) in content.lines().enumerate() {
            if !is_code_line(line) {
                continue;
            }
            if EMBED_TOKENS.iter().any(|tok| line.contains(tok)) {
                hits.push(format!("{}:{}: {}", f.display(), i + 1, line.trim()));
            }
        }
    }
    hits.sort();
    assert!(
        hits.is_empty(),
        "no embedding/search-vector vocabulary may appear in fluent-db:\n{}",
        hits.join("\n")
    );
}

/// Consumer code imports the contract from `search-vector::embed` directly;
/// the `fluent-llm` re-export path is allow-listed only inside `fluent-llm`
/// itself (where the re-exports live). A consumer-side
/// `fluent_llm::…EmbeddingProvider…` import is a layering regression.
#[test]
fn no_consumer_imports_the_contract_via_fluent_llm() {
    const TOKENS: &[&str] = &[
        "EmbeddingProvider",
        "BatchEmbedding",
        "EmbeddingError",
        "CachedEmbeddingProvider",
        "MemoryEmbeddingStore",
        "NoopEmbedding",
        "SqliteEmbeddingStore",
        "EmbeddingStore",
        "check_embed_batch_output",
        "validate_embed_batch",
    ];
    let root = src_root();
    let mut files = Vec::new();
    rs_files(&root, &mut files);
    let mut hits = Vec::new();
    for f in files {
        if under_src_llm(&f) {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&f) else {
            continue;
        };
        for (i, line) in content.lines().enumerate() {
            if !is_code_line(line) {
                continue;
            }
            let t = line.trim_start();
            if t.contains("fluent_llm") && TOKENS.iter().any(|tok| t.contains(tok)) {
                hits.push(format!("{}:{}: {t}", f.display(), i + 1));
            }
        }
    }
    hits.sort();
    assert!(
        hits.is_empty(),
        "consumer code must import the embedding contract from search-vector::embed, never via fluent_llm:\n{}",
        hits.join("\n")
    );
}

/// Fixture-must-fail pins for the matchers above: each guard is fed a
/// duplicate definition and must flag it, and fed its allow-listed shape
/// and must stay silent. If a matcher rots, the workspace-wide test above
/// could pass while violations hide.
#[test]
fn guard_matchers_flag_fixtures_and_spare_allow_lists() {
    // Definition matcher: flags real definitions, spares comments and uses.
    assert!(defines(
        "pub trait EmbeddingProvider: Send + Sync {",
        "pub trait EmbeddingProvider"
    ));
    assert!(!defines(
        "// pub trait EmbeddingProvider (discussed here)",
        "pub trait EmbeddingProvider"
    ));
    assert!(!defines(
        "pub use search_vector::embed::EmbeddingProvider;",
        "pub trait EmbeddingProvider"
    ));
    assert!(!defines(
        "impl EmbeddingProvider for Fixed {",
        "pub trait EmbeddingProvider"
    ));

    // Grandfathered harness arm: still a `pub fn cosine_similarity`, so the
    // kernel test (not a skip) owns it by path.
    assert!(defines(
        "pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {",
        "pub fn cosine_similarity"
    ));

    // Row-op allow-list: connection/table/error paths are clean, anything
    // else in embed.rs fails.
    let clean = "let store = fluent_db::store::SqliteStore::open(&self.path).ok()?;";
    assert!(EMBED_DB_ROW_OPS.iter().any(|op| clean.contains(op)));
    let leak = "let store: fluent_db::concepts::ConceptStore = setup();";
    assert!(!EMBED_DB_ROW_OPS.iter().any(|op| leak.contains(op)));

    // Crate classifiers: exact on `llm` and `db`, never fooled by prefixes
    // or `..` segments.
    assert!(under_src_llm(Path::new("/x/src/llm/src/cache.rs")));
    assert!(under_src_llm(Path::new(
        "/x/src/search-vector/../llm/tests/cache.rs"
    )));
    assert!(!under_src_llm(Path::new("/x/src/wasm-llm-tools/src/x.rs")));
    assert!(under_src_db(Path::new("/x/src/db/src/store.rs")));
    assert!(!under_src_db(Path::new("/x/src/fluent-db/src/x.rs")));

    // Runtime-freedom matcher: flags executors/bridges, spares the macro.
    let bridge = "let v = tokio::task::block_in_place(|| h.block_on(f));";
    assert!(
        CONTRACT_FORBIDDEN_RUNTIME
            .iter()
            .any(|tok| bridge.contains(tok))
    );
    let decl = "#[async_trait::async_trait]";
    assert!(
        !CONTRACT_FORBIDDEN_RUNTIME
            .iter()
            .any(|tok| decl.contains(tok)),
        "the async_trait macro is syntax, not a runtime"
    );
}

/// The contract file names no runtime: sync-first means the trait's home
/// compiles for every caller (tokio, `fluent-concurrency`, crossbeam/rayon)
/// without naming any of them. Async lives at caller edges only.
#[test]
fn contract_names_no_runtime() {
    let embed = src_root().join("search-vector/src/embed.rs");
    let content = std::fs::read_to_string(&embed).expect("read embed.rs");
    let mut hits = Vec::new();
    for (i, line) in content.lines().enumerate() {
        if !is_code_line(line) {
            continue;
        }
        if CONTRACT_FORBIDDEN_RUNTIME
            .iter()
            .any(|tok| line.contains(tok))
        {
            hits.push(format!("{}:{}: {}", embed.display(), i + 1, line.trim()));
        }
    }
    assert!(
        hits.is_empty(),
        "search-vector/src/embed.rs must name no runtime:\n{}",
        hits.join("\n")
    );
}
