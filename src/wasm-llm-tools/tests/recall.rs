//! Recall calibration: control corpus, failure-mode probes, and the
//! fusion contract.
//!
//! Corpus (4 tools, 2-D craft embeddings — no model involved):
//! - `email-sender`: "compose and dispatch electronic correspondence to
//!   recipients", tags `[messaging, delivery]`, `[0.9, 0.1]`
//! - `calculator`: "arithmetic evaluation of sums products and quotients",
//!   tags `[math]`, `[0.1, 0.9]`
//! - `file-search`: "locate documents on disk by name fragment", tags
//!   `[files]`, `[0.8, 0.2]`
//! - `weather`: "current atmospheric conditions and forecasts", tags
//!   `[meteo]`, `[0.2, 0.8]`

use super::*;
use fluent_types::ToolDescriptor;

fn descriptor(name: &str, description: &str, tags: &[&str]) -> ToolDescriptor {
    ToolDescriptor {
        name: name.to_string(),
        description: description.to_string(),
        input_schema: serde_json::json!({"type": "object"}),
        tags: tags.iter().map(|s| (*s).to_string()).collect(),
        version: 1,
    }
}

fn library() -> ToolLibrary {
    let mut lib = ToolLibrary::open_in_memory().expect("in-memory library");
    lib.register(
        &descriptor(
            "email-sender",
            "compose and dispatch electronic correspondence to recipients",
            &["messaging", "delivery"],
        ),
        Some(&[0.9, 0.1]),
    )
    .expect("register");
    lib.register(
        &descriptor(
            "calculator",
            "arithmetic evaluation of sums products and quotients",
            &["math"],
        ),
        Some(&[0.1, 0.9]),
    )
    .expect("register");
    lib.register(
        &descriptor(
            "file-search",
            "locate documents on disk by name fragment",
            &["files"],
        ),
        Some(&[0.8, 0.2]),
    )
    .expect("register");
    lib.register(
        &descriptor(
            "weather",
            "current atmospheric conditions and forecasts",
            &["meteo"],
        ),
        Some(&[0.2, 0.8]),
    )
    .expect("register");
    lib
}

// Failure-mode probe F4a: keyword recall alone misses a paraphrase whose
// tokens never appear in the tool text ("mail report bob" shares nothing
// with "compose and dispatch electronic correspondence to recipients").
// This passing test pins the miss the fusion exists to fix.
#[test]
fn keyword_only_misses_paraphrase() {
    let lib = library();
    assert!(
        lib.keyword_ranked("mail report bob").is_empty(),
        "no token overlap means no keyword recall"
    );
}

// Failure-mode probe F4b: semantic recall alone misfires on an exact name
// when the query embedding is unhelpful — `[1.0, 0.0]` is nearest the
// *wrong* tool, so the top hit is not `calculator`.
#[test]
fn embedding_only_misfires_on_exact_name() {
    let lib = library();
    let ranked = lib.semantic_ranked(&[1.0, 0.0]);
    assert!(!ranked.is_empty(), "semantic arm fires");
    assert_ne!(
        ranked[0].0, "calculator",
        "unhelpful embedding misfires: top hit is {}",
        ranked[0].0
    );
    assert_eq!(ranked[0].0, "email-sender");
}

#[test]
fn keyword_only_hits_exact_name() {
    let lib = library();
    let ranked = lib.keyword_ranked("calculator");
    assert_eq!(ranked.len(), 1);
    assert_eq!(ranked[0].0, "calculator");
}

#[test]
fn fused_recall_resolves_paraphrase() {
    let lib = library();
    let hits = lib.recall("mail report bob", Some(&[0.9, 0.1]), 5);
    assert!(!hits.is_empty(), "fusion recovers the paraphrase");
    assert_eq!(hits[0].name, "email-sender");
}

#[test]
fn fused_recall_resolves_exact_name_despite_bad_embedding() {
    let lib = library();
    // Keyword rank-0 plus a fourth-place semantic vote still outranks a
    // semantic-only winner: the lexical anchor wins ties in spirit.
    let hits = lib.recall("calculator", Some(&[1.0, 0.0]), 5);
    assert_eq!(hits[0].name, "calculator");
}

#[test]
fn calibration_labeled_pairs_recall_at_one() {
    let lib = library();
    let pairs = [
        ("mail report bob", vec![0.9, 0.1], "email-sender"),
        ("calculator", vec![1.0, 0.0], "calculator"),
        ("find my budget spreadsheet", vec![0.8, 0.2], "file-search"),
    ];
    let mut correct = 0;
    for (query, embedding, expected) in &pairs {
        let hits = lib.recall(query, Some(embedding), 5);
        assert!(!hits.is_empty(), "query {query:?} must recall something");
        if hits[0].name == *expected {
            correct += 1;
        }
    }
    assert_eq!(
        correct,
        pairs.len(),
        "recall@1 must be perfect on the labeled set"
    );
}

#[test]
fn control_group_returns_empty() {
    let lib = library();
    // No lexical overlap with any tool text, and no embedding arm: the
    // library must stay silent rather than guess.
    assert!(
        lib.recall("quantum banana extradition", None, 5).is_empty(),
        "out-of-library query yields no hits"
    );
    // Even with an embedding, far-from-everything stays silent.
    assert!(
        lib.recall("quantum banana extradition", Some(&[-1.0, 0.0]), 5)
            .is_empty(),
        "unrelated embedding yields no hits"
    );
}

#[test]
fn empty_query_and_zero_k_are_empty() {
    let lib = library();
    // No text and no vector: nothing to match on — fail closed.
    assert!(lib.recall("", None, 5).is_empty());
    assert!(lib.recall("   ", None, 5).is_empty());
    assert!(lib.recall("calculator", Some(&[0.1, 0.9]), 0).is_empty());
    // An empty query string with a real embedding still recalls
    // semantically (mirrors the knn_search empty-query branch).
    assert!(!lib.recall("", Some(&[0.9, 0.1]), 5).is_empty());
}

#[test]
fn reregistration_replaces_description_and_embedding() {
    let mut lib = library();
    lib.register(
        &descriptor("calculator", "complex matrix decompositions", &["math"]),
        Some(&[0.9, 0.1]),
    )
    .expect("re-register");
    // Old vocabulary is gone: "arithmetic" no longer recalls it...
    assert!(lib.keyword_ranked("arithmetic").is_empty());
    // ...and the new vocabulary does.
    assert_eq!(lib.keyword_ranked("matrix").len(), 1);
}

#[test]
fn library_persists_across_reopen() {
    let dir = tempfile::tempdir().expect("tmpdir");
    let path = dir.path().join("tools.db");
    {
        let mut lib = ToolLibrary::open(&path).expect("open");
        lib.register(
            &descriptor("calculator", "arithmetic evaluation", &["math"]),
            Some(&[0.1, 0.9]),
        )
        .expect("register");
    }
    let lib = ToolLibrary::open(&path).expect("reopen");
    let hits = lib.recall("calculator", None, 5);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].name, "calculator");
}
