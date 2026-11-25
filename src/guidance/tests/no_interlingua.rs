//! M14 call-graph gate: interlingua + frames stay out of guidance's
//! hot paths. Fails on reintroduction — any new reference to the
//! stripped surface breaks this test by name, and the fix is removal,
//! never an allow-list entry (the M10 verdict kept no interlingua
//! route, so the exception list is empty by measurement).
//!
//! Banned surface (all M10-or-earlier footholds, none with a prod
//! caller left): `InterlinguaResolver` (spacy bridge), `interlingua::`
//! paths, `query_plausibility` (its sole guidance consumer), the
//! spacy frame extractor, and `resolve_doc` (the stamping entry).
//! Note: comment lines count as references (accepted cost — a comment
//! naming the surface fails loudly here rather than drifting silent).
//! Taxonomy (`ConceptStore`, `InterlinguaId` as registry keys,
//! `grounded_first`, the term funnel) is NOT banned — it is a
//! separate feature with its own calibration doctrine.
//!
//! Included via `#[path]` forwarder in `lib.rs` (crate-level gate,
//! hosted at the crate root). Hermetic: source grep only.

use std::path::{Path, PathBuf};

/// Substrings that must not appear in any guidance source file.
const BANNED: &[&str] = &[
    "InterlinguaResolver",
    "interlingua::",
    "query_plausibility",
    "spacy_rs::frame",
    "FrameExtractor",
    "resolve_doc",
];

fn crate_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn source_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read dir") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            source_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            // The gate file names the banned surface to ban it — it
            // never counts as a reference.
            if path.ends_with("tests/no_interlingua.rs") {
                continue;
            }
            out.push(path);
        }
    }
}

/// The init-path structural pin beside the grep: the stock pipeline
/// guidance builds (`en_default`, resolver `None`) carries exactly
/// the four lean stages — no `frame`, no `resolve`, no `yago_resolve`.
/// Stages absent at build are cost absent per query; the grep above
/// keeps them absent.
#[test]
fn stock_pipeline_carries_no_frame_or_resolve_stages() {
    let pipeline = spacy_rs::pipeline::NlpPipeline::en_default().expect("pipeline builds");
    let stages = pipeline.stages().stage_names();
    for banned in ["frame", "resolve", "yago_resolve"] {
        assert!(
            !stages.iter().any(|name| name == banned),
            "stripped stage {banned} registered on the stock pipeline: {stages:?}"
        );
    }
    assert_eq!(
        stages,
        vec![
            "annotate".to_string(),
            "validate".to_string(),
            "attach".to_string(),
            "sentencize".to_string()
        ],
        "stock stage list changed: {stages:?}"
    );
}

#[test]
fn no_hot_path_caller_references_the_stripped_surface() {
    let root = crate_root();
    let mut files = Vec::new();
    source_files(&root.join("src"), &mut files);
    source_files(&root.join("tests"), &mut files);
    files.sort();
    let mut hits = Vec::new();
    for path in &files {
        let content = std::fs::read_to_string(path).expect("read rs");
        for (index, line) in content.lines().enumerate() {
            for banned in BANNED {
                if line.contains(banned) {
                    hits.push(format!(
                        "{}:{} references {banned}",
                        path.strip_prefix(&root)
                            .unwrap_or(path)
                            .display(),
                        index + 1
                    ));
                }
            }
        }
    }
    assert!(
        hits.is_empty(),
        "stripped interlingua/frames surface referenced (cut the caller, never allow-list it):\n{}",
        hits.join("\n")
    );
}
