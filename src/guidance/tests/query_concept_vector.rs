//! Concept-vector contract: deterministic normalized-sequence
//! embeddings beside the text path. Same normalization yields
//! byte-identical vectors; spelling variants converge while raw
//! surface splits them; q8 ranks like f32; fixture HNSW agrees
//! with exact (random control ~0). Included via `#[path]`
//! forwarder in `query/concept_vector.rs`.

use super::*;

fn bits(vector: &[f32]) -> Vec<u32> {
    vector.iter().map(|v| v.to_bits()).collect()
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
    let norm = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>().sqrt();
    dot / (norm(a) * norm(b)).max(f32::MIN_POSITIVE)
}

#[test]
fn same_normalization_is_byte_identical_and_order_free() {
    let first = concept_vector(&["tally".to_string(), "items".to_string()]);
    let second = concept_vector(&["items".to_string(), "tally".to_string()]);
    assert_eq!(bits(&first), bits(&second), "set semantics, not sequence");
    let third = concept_vector(&["tally".to_string(), "items".to_string()]);
    assert_eq!(bits(&first), bits(&third), "deterministic across calls");
    let other = concept_vector(&["zebra".to_string()]);
    assert_ne!(bits(&first), bits(&other));
    let norm: f32 = first.iter().map(|x| x * x).sum::<f32>().sqrt();
    assert!((norm - 1.0).abs() < 1e-5, "unit norm: {norm}");
}

#[test]
fn spelling_variants_converge_where_raw_surface_splits() {
    // `tallyItems` vs `tally items`: camel-aware normalization maps
    // both to {tally, items}; raw tokens fuse the camel form apart.
    let camel = concept_query_vector("tallyItems");
    let spaced = concept_query_vector("tally items");
    assert!(
        cosine(&camel, &spaced) > 0.99,
        "concept holds across spellings"
    );
    let raw_camel = raw_query_vector("tallyItems");
    let raw_spaced = raw_query_vector("tally items");
    assert!(
        cosine(&raw_camel, &raw_spaced) < 0.5,
        "raw surface splits the spellings"
    );
    let unrelated = concept_query_vector("zebra qqq");
    assert!(
        cosine(&camel, &unrelated).abs() < 0.35,
        "junk stays flat"
    );
}

#[test]
fn quantized_ranking_matches_full_precision_on_fixture() {
    let phrases = [
        "tally items",
        "totals two numbers",
        "alpha helper",
        "beta runner",
        "gamma box",
        "delta child",
        "render leaderboard",
        "sync engine",
        "fuse candidates",
        "resolve live findings",
        "phrase postings",
        "concept vectors",
        "vector backend",
        "hybrid plan",
        "recall loop",
        "search index",
        "fragment table",
        "file filter",
        "query terms",
        "gate floor",
    ];
    let query = concept_query_vector("tally items");
    let f32_ranked = rank_exact_f32(&query, &phrases);
    let q8_ranked = rank_exact_q8(&query, &phrases);
    assert_eq!(
        &f32_ranked[..3],
        &q8_ranked[..3],
        "q8 keeps the top-3 order: {f32_ranked:?} vs {q8_ranked:?}"
    );
}

#[test]
fn fixture_hnsw_agrees_with_exact_and_random_control_scores_near_zero() {
    let phrases = [
        "tally items",
        "totals two numbers",
        "alpha helper",
        "beta runner",
        "gamma box",
        "delta child",
        "render leaderboard",
        "sync engine",
        "fuse candidates",
        "resolve live findings",
    ];
    let index = build_fixture_hnsw(&phrases);
    let query = concept_query_vector("alpha helper");
    let (ann_id, ann_sim) = hnsw_top1(&index, &query).expect("ann hit");
    let (exact_id, exact_sim) = brute_top1(&query, &phrases);
    assert_eq!(ann_id, exact_id, "ann agrees with exact top-1");
    assert!(
        (ann_sim - exact_sim).abs() < 0.05,
        "scores close: {ann_sim} vs {exact_sim}"
    );
    let random = concept_vector(&["xqz".to_string(), "zxq".to_string()]);
    let (_, random_sim) = hnsw_top1(&index, &random).expect("control hit");
    assert!(
        random_sim.abs() < 0.35,
        "random control scores near zero: {random_sim}"
    );
}

/// Corpus-scale ANN-vs-exact agreement over the real fragment
/// index. Soak-gated: needs a built index with concept vectors.
/// Run with `GUIDANCE_CONCEPT_AGREEMENT_DB` pointing at one.
#[test]
#[ignore = "soak-gated: corpus ANN agreement needs a built concept index"]
fn corpus_ann_agreement_over_real_index() {
    let db = std::env::var("GUIDANCE_CONCEPT_AGREEMENT_DB").expect("set the index path");
    let report = corpus_agreement(&std::path::PathBuf::from(db), 50);
    assert!(
        report.top1_agreement >= 0.95,
        "ann must agree with exact: {report:?}"
    );
    assert!(
        report.random_control_mean.abs() < 0.2,
        "random control near zero: {report:?}"
    );
}
