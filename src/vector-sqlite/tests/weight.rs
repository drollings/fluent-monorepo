//! Backend weight pin: `vector-sqlite` must never pull tantivy, HNSW, or
//! embedder stacks. Scans the `[dependencies]` section of this crate's own
//! manifest (dev-dependencies are exempt: they never ship to consumers).

#[test]
fn sqlite_backend_carries_no_heavy_search_deps() {
    const BANNED: &[&str] = &[
        "tantivy",
        "hnsw",
        "search-vector",
        "search_vector",
        "fluent-llm",
        "fluent_llm",
        "fastembed",
        "ort",
    ];
    let manifest = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let content = std::fs::read_to_string(&manifest).expect("read own manifest");
    let mut in_deps = false;
    let mut hits = Vec::new();
    for line in content.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            in_deps = t == "[dependencies]";
            continue;
        }
        if in_deps && BANNED.iter().any(|b| t.contains(b)) {
            hits.push(t.to_string());
        }
    }
    assert!(
        hits.is_empty(),
        "vector-sqlite [dependencies] must stay light (no tantivy/HNSW/embedders):\n{}",
        hits.join("\n")
    );
}
