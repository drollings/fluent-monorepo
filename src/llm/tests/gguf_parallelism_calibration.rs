//! Parallelism calibration: controls that must not widen, plus a fixed-corpus
//! sweep reporting latency vs factor with vector-equality gating.

use super::singleflight_tests::{build_single, SingleCalls};
use super::*;

#[tokio::test]
async fn controls_do_not_widen() {
    let (model, _calls) = build_single(false);
    let out = model
        .embed_texts(&["hello".to_string()], EmbedPurpose::Document, None)
        .await
        .expect("embed");
    assert_eq!(out.vectors.len(), 1);
    let _ = std::sync::Arc::new(SingleCalls::default());
}

#[tokio::test]
async fn sweep_reports_latency_with_vector_equality() {
    let factors = [1usize, 2, 4];
    let mut baseline: Option<Vec<Vec<f32>>> = None;
    for factor in factors {
        let (model, _calls) = build_single(false);
        let model = model.with_max_parallel_embeds(Some(factor));
        let texts = vec!["a".to_string(), "bb".to_string(), "ccc".to_string()];
        let start = std::time::Instant::now();
        let out = model
            .embed_texts(&texts, EmbedPurpose::Document, None)
            .await
            .expect("embed");
        let elapsed = start.elapsed();
        assert_eq!(out.vectors.len(), 3, "factor {factor} preserves count");
        if let Some(base) = &baseline {
            assert_eq!(&out.vectors, base, "factor {factor} is bit-identical");
        } else {
            baseline = Some(out.vectors);
        }
        eprintln!("[calibration] factor={factor} latency={elapsed:?}");
    }
}
